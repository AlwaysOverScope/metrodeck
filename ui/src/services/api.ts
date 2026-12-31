import type {
  AccountProfileResponse,
  ActivateBranchRequest,
  ActiveBranchSession,
  AgentBackgroundActivity,
  AgentGoalState,
  AgentSessionSpec,
  AgentTranscriptResponse,
  ApplyUpdateRequest,
  ApprovalItem,
  BranchesOverviewResponse,
  BranchJobStatus,
  BrowserPreviewTab,
  BuildVersionInfo,
  ClawtreeSendRequest,
  ClawtreeSendResponse,
  ClawtreeSession,
  CloseProjectResourcesResponse,
  CodeFileDiffResponse,
  CompatibilityReconciliationResult,
  CompatibilitySelfTestReport,
  CompleteOnboardingRequest,
  ConnectInfraRequest,
  CreateProjectRequest,
  CreateProjectSecretRequest,
  CreateRemoteRepoRequest,
  CreateVmTerminalRequest,
  DashboardOverview,
  DecideApprovalRequest,
  DefaultSecretVaultResponse,
  DeleteProjectResponse,
  Entity,
  ExtensionCatalogItem,
  ExtensionPackage,
  ExternalSecretClis,
  FilePreviewResponse,
  GitFetchRequest,
  GitOperationResponse,
  GitPullRequest,
  GitPushRequest,
  GitRepoSummary,
  GitStatusResponse,
  HealthResponse,
  HostEnvironmentCapabilities,
  HostRuntimeStatus,
  HostSpec,
  InfraAuthMode,
  InfraConnectivityMode,
  InfraEndpointCandidate,
  InfraSnapshot,
  InfraTelemetryIngest,
  InstallExtensionRequest,
  InstallInfraProviderRequest,
  InstallInfraSshRequest,
  LinkAccountRequest,
  LinkedIdentityAccount,
  LocalInfraStatusResponse,
  ManagedInfraMode,
  ManagedInfraSpec,
  McpServerIntegration,
  MigrateStorageRequest,
  MigrateVaultSecretsResponse,
  NoteFileResponse,
  NoteHistoryResponse,
  NotesTreeResponse,
  NoteTreeEntry,
  NotificationRecord,
  PermissionRule,
  Project,
  ProjectCodeOverview,
  ProjectGitSetup,
  ProjectSecretSpec,
  ProjectVmTarget,
  ProjectWorkspaceInfo,
  ProviderIntegration,
  ProviderLoginSession,
  PushSetupSyncRequest,
  RecordUsageRequest,
  SessionAllocationMode,
  SetProviderCredentialsRequest,
  SetupNetbirdRequest,
  UpdateMcpIntegrationRequest,
  UpsertMcpIntegrationRequest,
  SetupNetbirdResponse,
  SetupSyncBundle,
  SetupSyncProfile,
  SetupTailscaleRequest,
  SetupTailscaleResponse,
  SimulateCompatibilityRequest,
  SpawnAgentRequest,
  StartOAuthLinkRequest,
  StartProviderLoginRequest,
  StorageStatusResponse,
  StopBranchRequest,
  SubmitCodeReviewRequest,
  SyncRequest,
  SyncResponse,
  SystemUpdateStatusResponse,
  TaskItem,
  TestExtensionActionRequest,
  TierCapabilitiesResponse,
  ToolAllowRule,
  ToolDefinition,
  ToolInvokeRequest,
  ToolInvokeResponse,
  UpdateConfig,
  UpdateConfigPatch,
  UpdateExtensionRequest,
  UpdateJobState,
  UpdateLocalInfraRequest,
  UpdateProjectInfrasRequest,
  UpdateProjectSecretRequest,
  UpdateUsageConfigRequest,
  UpsertProviderIntegrationRequest,
  UsageSummaryResponse,
  VmTerminalSession,
  VsCodeStatusResponse,
} from '@/types/protocol';
import type {
  LaunchExplorationTaskRequest,
  SpecFlowCommentCard,
  SpecFlowCommentMutationRequest,
  SpecFlowContextResponse,
  SpecFlowContextWriteRequest,
  SpecFlowDomainMemory,
  SpecFlowMemorySaveRequest,
  SpecFlowState,
  SpecFlowStateResponse,
  SpecFlowTask,
  SpecFlowTaskActionRequest,
  SpecFlowTasksResponse,
} from '@/types/specflow';
import { isLocalhostUrl, isSafeBearerEndpoint, transportAwareFetch } from './endpointRace';
import { APP_VERSION } from './version';

export class ApiHttpError extends Error {
  constructor(
    public readonly status: number,
    message: string,
    public readonly payload?: Record<string, unknown>
  ) {
    super(message);
    this.name = 'ApiHttpError';
  }
}

export interface ApiClientConfig {
  baseUrl: string;
  authToken?: string;
  /** Optional per-process loopback token for Android embedded core (`X-MetroDeck-Loopback-Token`). */
  loopbackToken?: string | null;
  /** Called once on HTTP 401 to refresh an expired OIDC JWT and retry the request seamlessly. */
  onUnauthorized?: () => Promise<string | null>;
  /** Called when an authenticated request still returns HTTP 401 after refresh failed. */
  onAuthExpired?: (path: string, payload?: Record<string, unknown>) => void;
}

export class AeApiClient {
  constructor(private getConfig: () => ApiClientConfig) {}

  private base(): string {
    return this.getConfig().baseUrl.replace(/\/+$/, '');
  }

  private headers(tokenOverride?: string | null): Record<string, string> {
    const h: Record<string, string> = {
      'Content-Type': 'application/json',
      Accept: 'application/json',
      'X-MetroDeck-Client-Version': APP_VERSION,
    };
    const cfg = this.getConfig();
    const base = this.base();
    const token = (tokenOverride ?? cfg.authToken)?.trim();
    if (token && isSafeBearerEndpoint(base)) {
      h.Authorization = `Bearer ${token}`;
    }
    const loopbackToken = cfg.loopbackToken?.trim();
    if (loopbackToken && isLocalhostUrl(base)) {
      h['X-MetroDeck-Loopback-Token'] = loopbackToken;
    }
    return h;
  }

  private async fetchWithTimeout(url: string, init: RequestInit, timeoutMs = 20_000): Promise<Response> {
    const controller = new AbortController();
    const outerSignal = init.signal;
    const onOuterAbort = () => controller.abort();
    if (outerSignal) {
      if (outerSignal.aborted) {
        controller.abort();
      } else {
        outerSignal.addEventListener('abort', onOuterAbort, { once: true });
      }
    }
    const tid = setTimeout(() => controller.abort(), timeoutMs);
    try {
      return await transportAwareFetch(url, { ...init, signal: controller.signal }, timeoutMs);
    } finally {
      clearTimeout(tid);
      if (outerSignal) {
        outerSignal.removeEventListener('abort', onOuterAbort);
      }
    }
  }

  private async request<T>(path: string, init?: RequestInit, timeoutMs = 20_000): Promise<T> {
    const url = `${this.base()}${path}`;
    let resp = await this.fetchWithTimeout(
      url,
      {
        ...init,
        headers: {
          ...this.headers(),
          ...(init?.headers ?? {}),
        },
      },
      timeoutMs
    );
    if (resp.status === 401) {
      const prevLoopback = this.getConfig().loopbackToken?.trim() || null;
      const refresher = this.getConfig().onUnauthorized;
      if (refresher) {
        const freshToken = await refresher().catch(() => null);
        const nextLoopback = this.getConfig().loopbackToken?.trim() || null;
        const loopbackRefreshed = Boolean(nextLoopback && nextLoopback !== prevLoopback);
        if ((freshToken && freshToken.trim()) || loopbackRefreshed) {
          resp = await this.fetchWithTimeout(
            url,
            {
              ...init,
              headers: {
                ...this.headers(freshToken || undefined),
                ...(init?.headers ?? {}),
              },
            },
            timeoutMs
          );
        }
      }
    }
    if (!resp.ok) {
      let msg = `HTTP ${resp.status}`;
      let payload: Record<string, unknown> | undefined;
      try {
        const body = (await resp.json()) as Record<string, unknown>;
        if (body && typeof body === 'object') {
          payload = body;
          if (typeof body.error === 'string' && body.error) msg = body.error;
        }
      } catch {
        // ignore parse failure
      }
      if (resp.status === 401) {
        this.getConfig().onAuthExpired?.(path, payload);
      }
      throw new ApiHttpError(resp.status, msg, payload);
    }
    return (await resp.json()) as T;
  }

  async health(): Promise<HealthResponse> {
    return this.request<HealthResponse>('/health', undefined, 6_000);
  }

  async overview(signal?: AbortSignal): Promise<DashboardOverview> {
    return this.request<DashboardOverview>(
      '/api/v1/dashboard/overview',
      signal ? { signal } : undefined,
      10_000
    );
  }

  async sync(req: SyncRequest, signal?: AbortSignal): Promise<SyncResponse> {
    // 15s timeout: survives brief remote SSD/SQLite spikes while still failing fast on blackholes
    return this.request<SyncResponse>(
      '/api/v1/sync',
      {
        method: 'POST',
        body: JSON.stringify(req),
        signal,
      },
      15_000
    );
  }

  async listEntities(kind?: string): Promise<Entity[]> {
    const q = kind ? `?kind=${encodeURIComponent(kind)}` : '';
    const data = await this.request<{ entities: Entity[] }>(`/api/v1/entities${q}`);
    return data.entities ?? [];
  }

  async listProjects(signal?: AbortSignal): Promise<Project[]> {
    const data = await this.request<{ projects: Project[] }>(
      '/api/v1/projects',
      signal ? { signal } : undefined,
      10_000
    );
    return data.projects ?? [];
  }

  async updateProject(
    id: string,
    patch: {
      name?: string;
      description?: string;
      category?: string;
      workspace_seed?: string;
    }
  ): Promise<{ project: Project; seq: number }> {
    return this.request<{ project: Project; seq: number }>(
      `/api/v1/projects/${encodeURIComponent(id)}`,
      {
        method: 'PATCH',
        body: JSON.stringify(patch),
      }
    );
  }

  async closeProjectResources(
    id: string,
    opts?: { remove_sessions?: boolean }
  ): Promise<CloseProjectResourcesResponse> {
    return this.request<CloseProjectResourcesResponse>(
      `/api/v1/projects/${encodeURIComponent(id)}/close-resources`,
      {
        method: 'POST',
        body: JSON.stringify({ remove_sessions: Boolean(opts?.remove_sessions) }),
      },
      30_000
    );
  }

  async deleteProject(id: string): Promise<DeleteProjectResponse> {
    return this.request<DeleteProjectResponse>(
      `/api/v1/projects/${encodeURIComponent(id)}`,
      {
        method: 'DELETE',
      },
      30_000
    );
  }

  async listTasks(projectId?: string): Promise<TaskItem[]> {
    const q = projectId ? `?project_id=${encodeURIComponent(projectId)}` : '';
    const data = await this.request<{ tasks: TaskItem[] }>(`/api/v1/tasks${q}`, undefined, 10_000);
    return data.tasks ?? [];
  }

  async listAgents(signal?: AbortSignal): Promise<AgentSessionSpec[]> {
    const data = await this.request<{ agents: AgentSessionSpec[] }>(
      '/api/v1/agents',
      signal ? { signal } : undefined,
      10_000
    );
    return data.agents ?? [];
  }

  async listApprovals(pendingOnly = false, signal?: AbortSignal): Promise<ApprovalItem[]> {
    const q = pendingOnly ? '?pending_only=true' : '';
    const data = await this.request<{ approvals: ApprovalItem[] }>(
      `/api/v1/approvals${q}`,
      signal ? { signal } : undefined,
      6_000
    );
    return data.approvals ?? [];
  }

  async listNotifications(): Promise<NotificationRecord[]> {
    const data = await this.request<{ notifications: NotificationRecord[] }>('/api/v1/notifications');
    return data.notifications ?? [];
  }

  async listInfra(): Promise<InfraSnapshot[]> {
    const data = await this.request<{ nodes: InfraSnapshot[] }>('/api/v1/infra');
    return data.nodes ?? [];
  }

  async ingestInfra(payload: InfraTelemetryIngest): Promise<{ snapshot: InfraSnapshot; seq: number }> {
    return this.request<{ snapshot: InfraSnapshot; seq: number }>('/api/v1/infra/telemetry', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  async listHosts(): Promise<HostSpec[]> {
    const data = await this.request<{ hosts: HostSpec[] }>('/api/v1/hosts');
    return data.hosts ?? [];
  }

  async getSystemEnvironments(): Promise<HostEnvironmentCapabilities> {
    const data = await this.request<{ environments: HostEnvironmentCapabilities }>(
      '/api/v1/system/environments'
    );
    return data.environments;
  }

  async upsertHost(spec: HostSpec): Promise<{ host: HostSpec }> {
    return this.request<{ host: HostSpec }>('/api/v1/hosts', {
      method: 'POST',
      body: JSON.stringify(spec),
    });
  }

  async hostStatus(id: string): Promise<HostRuntimeStatus> {
    return this.request<HostRuntimeStatus>(`/api/v1/hosts/${encodeURIComponent(id)}/status`);
  }

  async hostSpinUp(id: string): Promise<HostRuntimeStatus> {
    return this.request<HostRuntimeStatus>(`/api/v1/hosts/${encodeURIComponent(id)}/up`, {
      method: 'POST',
    });
  }

  async hostSpinDown(id: string): Promise<HostRuntimeStatus> {
    return this.request<HostRuntimeStatus>(`/api/v1/hosts/${encodeURIComponent(id)}/down`, {
      method: 'POST',
    });
  }

  async shutdownAgent(id: string): Promise<{ ok: boolean; shutdown_id: string }> {
    return this.request<{ ok: boolean; shutdown_id: string }>(
      `/api/v1/agents/${encodeURIComponent(id)}`,
      { method: 'DELETE' }
    );
  }

  async renameAgent(
    id: string,
    name: string
  ): Promise<{ ok: boolean; agent: AgentSessionSpec; seq?: number }> {
    return this.request<{ ok: boolean; agent: AgentSessionSpec; seq?: number }>(
      `/api/v1/agents/${encodeURIComponent(id)}`,
      {
        method: 'PATCH',
        body: JSON.stringify({ name }),
      }
    );
  }

  /**
   * Convert a live session to a different security profile. ACP sessions pick the new
   * permission flags up on their next turn; tmux sessions keep their launch-time flags until
   * they are restarted (the daemon reports which happened via `permission_mode_applies_now`).
   */
  async setAgentPermissionMode(
    id: string,
    permissionMode: string
  ): Promise<{
    ok: boolean;
    agent: AgentSessionSpec;
    permission_mode_applies_now?: boolean;
    seq?: number;
  }> {
    return this.request(`/api/v1/agents/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify({ permission_mode: permissionMode }),
    });
  }

  /**
   * Update a session's model version and/or reasoning effort.
   * For ACP sessions, AGY applies live via `session/set_model` and Claude/Codex apply on the next
   * turn (preserving conversation history). For tmux sessions, pass `restart_tmux: true` to
   * relaunch immediately with the updated `--model`/`--effort` flags.
   */
  async setAgentModel(
    id: string,
    opts: {
      model: string | null;
      effort: string | null;
      restart_tmux?: boolean;
    }
  ): Promise<{
    ok: boolean;
    agent: AgentSessionSpec;
    model_applies_now?: boolean;
    model_applied_live?: boolean;
    tmux_restarted?: boolean;
    seq?: number;
  }> {
    return this.request(`/api/v1/agents/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify({
        model: opts.model ?? '',
        effort: opts.effort ?? '',
        restart_tmux: Boolean(opts.restart_tmux),
      }),
    });
  }

  async setAgentMcps(
    id: string,
    mcpIds: string[]
  ): Promise<{ ok: boolean; agent: AgentSessionSpec; seq?: number }> {
    return this.request<{ ok: boolean; agent: AgentSessionSpec; seq?: number }>(
      `/api/v1/agents/${encodeURIComponent(id)}`,
      {
        method: 'PATCH',
        body: JSON.stringify({ mcp_ids: mcpIds }),
      }
    );
  }

  async forkAgent(id: string): Promise<{ ok: boolean; agent: AgentSessionSpec; forked_from: string }> {
    return this.request<{ ok: boolean; agent: AgentSessionSpec; forked_from: string }>(
      `/api/v1/agents/${encodeURIComponent(id)}/fork`,
      { method: 'POST' }
    );
  }

  async interruptAgent(id: string): Promise<{ ok: boolean; interrupted: boolean; sent_to_tmux: boolean }> {
    return this.request<{ ok: boolean; interrupted: boolean; sent_to_tmux: boolean }>(
      `/api/v1/agents/${encodeURIComponent(id)}/interrupt`,
      { method: 'POST' }
    );
  }

  async captureAgentTmux(
    id: string
  ): Promise<{ ok: boolean; content?: string; output?: string; text?: string; tmux_session?: string }> {
    return this.request<{
      ok: boolean;
      content?: string;
      output?: string;
      text?: string;
      tmux_session?: string;
    }>(`/api/v1/agents/${encodeURIComponent(id)}/tmux/capture`);
  }

  async sendAgentTmux(
    id: string,
    keys: string,
    enter = true
  ): Promise<{ ok: boolean; tmux_session?: string }> {
    return this.request<{ ok: boolean; tmux_session?: string }>(
      `/api/v1/agents/${encodeURIComponent(id)}/tmux/send`,
      {
        method: 'POST',
        body: JSON.stringify({ keys, enter }),
      }
    );
  }

  async listAgentQueue(id: string): Promise<{
    ok: boolean;
    agent_id: string;
    items: Array<{ id: string; agent_id: string; prompt: string; source: string; created_at: string }>;
    count: number;
  }> {
    return this.request(`/api/v1/agents/${encodeURIComponent(id)}/queue`, undefined, 6_000);
  }

  async sendQueuedPromptNow(
    id: string,
    queueId: string
  ): Promise<{
    ok: boolean;
    agent_id: string;
    items: Array<{ id: string; agent_id: string; prompt: string; source: string; created_at: string }>;
    count: number;
    seq?: number;
  }> {
    return this.request(
      `/api/v1/agents/${encodeURIComponent(id)}/queue/${encodeURIComponent(queueId)}/send_now`,
      { method: 'POST' },
      // Sending interrupts the agent's running turn first; on a busy host (and through a peer
      // daemon, which waits up to 90 s) that can take far longer than the usual 20 s.
      100_000
    );
  }

  async deleteQueuedPrompt(
    id: string,
    queueId: string
  ): Promise<{
    ok: boolean;
    agent_id: string;
    items: Array<{ id: string; agent_id: string; prompt: string; source: string; created_at: string }>;
    count: number;
    seq?: number;
  }> {
    return this.request(
      `/api/v1/agents/${encodeURIComponent(id)}/queue/${encodeURIComponent(queueId)}`,
      { method: 'DELETE' }
    );
  }

  async updateAgentQueuedPrompt(
    agentId: string,
    queueId: string,
    prompt: string
  ): Promise<{
    ok: boolean;
    agent_id: string;
    items: Array<{ id: string; agent_id: string; prompt: string; source: string; created_at: string }>;
    count: number;
    seq?: number;
  }> {
    return this.request(
      `/api/v1/agents/${encodeURIComponent(agentId)}/queue/${encodeURIComponent(queueId)}`,
      {
        method: 'PATCH',
        body: JSON.stringify({ prompt }),
      }
    );
  }

  /** Pause a queued prompt while it is edited (repeat to renew the lease), or release it. */
  async holdAgentQueuedPrompt(
    agentId: string,
    queueId: string,
    hold: boolean
  ): Promise<{
    ok: boolean;
    items?: Array<{ id: string; agent_id: string; prompt: string; source: string; created_at: string }>;
    seq?: number;
  }> {
    return this.request(
      `/api/v1/agents/${encodeURIComponent(agentId)}/queue/${encodeURIComponent(queueId)}/hold`,
      { method: 'POST', body: JSON.stringify({ hold }) }
    );
  }

  async getAgentGoal(
    agentId: string
  ): Promise<{ ok: boolean; agent_id: string; goal: AgentGoalState | null }> {
    return this.request(`/api/v1/agents/${encodeURIComponent(agentId)}/goal`);
  }

  async setAgentGoal(
    agentId: string,
    req: {
      objective: string;
      criteria?: string | null;
      max_iterations?: number;
      delay_secs?: number;
    }
  ): Promise<{ ok: boolean; agent_id: string; goal: AgentGoalState; seq?: number }> {
    return this.request(`/api/v1/agents/${encodeURIComponent(agentId)}/goal`, {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async stopAgentGoal(
    agentId: string,
    status?: 'paused' | 'cancelled' | 'completed' | string
  ): Promise<{ ok: boolean; agent_id: string; goal?: AgentGoalState | null; stopped?: boolean; seq?: number }> {
    const qs = status ? `?status=${encodeURIComponent(status)}` : '';
    return this.request(`/api/v1/agents/${encodeURIComponent(agentId)}/goal${qs}`, {
      method: 'DELETE',
    });
  }

  async getAgentBackground(
    agentId: string
  ): Promise<{ ok?: boolean } & AgentBackgroundActivity> {
    return this.request(`/api/v1/agents/${encodeURIComponent(agentId)}/background`, undefined, 10_000);
  }

  async respondAgentApproval(
    agentId: string,
    req: {
      choice?: string;
      decision?: 'allow_once' | 'allow_always' | 'deny' | string;
      always_allow?: boolean;
      tool_pattern?: string | null;
      scope?: string | null;
      runtime?: string | null;
      keys?: string | null;
      option_index?: number | null;
    }
  ): Promise<{
    ok: boolean;
    choice?: string;
    decision?: string;
    saved_rule?: ToolAllowRule | null;
    sent_keys?: string | null;
    seq?: number;
  }> {
    const body = {
      ...req,
      choice: req.choice ?? req.decision ?? 'allow',
      always_allow: req.always_allow ?? req.decision === 'allow_always',
    };
    return this.request(`/api/v1/agents/${encodeURIComponent(agentId)}/approval-response`, {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }

  async uploadAgentAttachment(
    id: string,
    payload: { filename?: string; mime_type: string; data_base64: string }
  ): Promise<{
    ok: boolean;
    agent_id: string;
    filename: string;
    path: string;
    url: string;
    mime_type: string;
    size_bytes: number;
  }> {
    return this.request(
      `/api/v1/agents/${encodeURIComponent(id)}/attachments`,
      {
        method: 'POST',
        body: JSON.stringify(payload),
      },
      45_000
    );
  }

  async getAgentTranscript(
    id: string,
    opts?: { limit?: number; beforeIndex?: number; beforeId?: string; signal?: AbortSignal }
  ): Promise<AgentTranscriptResponse> {
    const params = new URLSearchParams();
    if (typeof opts?.limit === 'number' && opts.limit > 0) {
      params.set('limit', String(Math.floor(opts.limit)));
    }
    if (typeof opts?.beforeIndex === 'number' && opts.beforeIndex >= 0) {
      params.set('before_index', String(Math.floor(opts.beforeIndex)));
    }
    if (typeof opts?.beforeId === 'string' && opts.beforeId.trim().length > 0) {
      params.set('before_id', opts.beforeId.trim());
    }
    const qs = params.toString();
    const suffix = qs ? `?${qs}` : '';
    return this.request<AgentTranscriptResponse>(
      `/api/v1/agents/${encodeURIComponent(id)}/transcript${suffix}`,
      opts?.signal ? { signal: opts.signal } : undefined,
      10_000
    );
  }

  async listTools(): Promise<ToolDefinition[]> {
    const data = await this.request<{ tools: ToolDefinition[] }>('/api/v1/tools');
    return data.tools ?? [];
  }

  async registerTool(tool: ToolDefinition): Promise<{ tool: ToolDefinition }> {
    return this.request<{ tool: ToolDefinition }>('/api/v1/tools', {
      method: 'POST',
      body: JSON.stringify(tool),
    });
  }

  async invokeTool(name: string, req: ToolInvokeRequest): Promise<ToolInvokeResponse> {
    return this.request<ToolInvokeResponse>(`/api/v1/tools/${encodeURIComponent(name)}/invoke`, {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async listPermissions(): Promise<PermissionRule[]> {
    const data = await this.request<{ rules: PermissionRule[] }>('/api/v1/permissions');
    return data.rules ?? [];
  }

  async upsertPermission(rule: PermissionRule): Promise<{ rule: PermissionRule }> {
    return this.request<{ rule: PermissionRule }>('/api/v1/permissions', {
      method: 'POST',
      body: JSON.stringify(rule),
    });
  }

  async listToolPermissions(): Promise<ToolAllowRule[]> {
    const data = await this.request<{ rules?: ToolAllowRule[] }>('/api/v1/tool-permissions');
    return data.rules ?? [];
  }

  async addToolPermission(req: {
    tool_pattern: string;
    scope?: string;
    runtime?: string;
  }): Promise<{ ok: boolean; rule: ToolAllowRule; rules?: ToolAllowRule[] }> {
    return this.request('/api/v1/tool-permissions', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async deleteToolPermission(
    id: string
  ): Promise<{ ok: boolean; deleted_id?: string; rules?: ToolAllowRule[] }> {
    return this.request(`/api/v1/tool-permissions/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  async listClawtreeSessions(signal?: AbortSignal): Promise<ClawtreeSession[]> {
    const data = await this.request<{ sessions: ClawtreeSession[] }>(
      '/api/v1/clawtree/sessions',
      signal ? { signal } : undefined,
      6_000
    );
    return data.sessions ?? [];
  }

  async clawtreeSend(req: ClawtreeSendRequest): Promise<ClawtreeSendResponse> {
    return this.request<ClawtreeSendResponse>('/api/v1/clawtree/send', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  // --------------------------------------------------------------------------
  // AI Provider Integrations (Isolated Credentials & Interactive Login)
  // --------------------------------------------------------------------------

  async listIntegrations(): Promise<{
    integrations: ProviderIntegration[];
    active_logins: ProviderLoginSession[];
    isolated_from_host_user: boolean;
    peer_integrations?: Array<{
      infra_id: string;
      infra_name: string;
      integrations: ProviderIntegration[];
    }>;
  }> {
    return this.request<{
      integrations: ProviderIntegration[];
      active_logins: ProviderLoginSession[];
      isolated_from_host_user: boolean;
      peer_integrations?: Array<{
        infra_id: string;
        infra_name: string;
        integrations: ProviderIntegration[];
      }>;
    }>('/api/v1/integrations', undefined, 10_000);
  }

  async upsertIntegration(
    req: UpsertProviderIntegrationRequest
  ): Promise<{ integration: ProviderIntegration; seq: number }> {
    return this.request<{ integration: ProviderIntegration; seq: number }>('/api/v1/integrations', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async deleteIntegration(id: string): Promise<{ ok: boolean; deleted_id: string; seq: number }> {
    return this.request<{ ok: boolean; deleted_id: string; seq: number }>(
      `/api/v1/integrations/${encodeURIComponent(id)}`,
      { method: 'DELETE' }
    );
  }

  // --------------------------------------------------------------------------
  // External MCP Server Integrations
  // --------------------------------------------------------------------------

  async listMcpIntegrations(): Promise<{ mcps: McpServerIntegration[] }> {
    return this.request<{ mcps: McpServerIntegration[] }>('/api/v1/mcps');
  }

  async upsertMcpIntegration(
    req: UpsertMcpIntegrationRequest
  ): Promise<{ ok: boolean; mcp: McpServerIntegration; seq: number }> {
    return this.request<{ ok: boolean; mcp: McpServerIntegration; seq: number }>('/api/v1/mcps', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async patchMcpIntegration(
    id: string,
    req: UpdateMcpIntegrationRequest
  ): Promise<{ ok: boolean; mcp: McpServerIntegration; seq: number }> {
    return this.request<{ ok: boolean; mcp: McpServerIntegration; seq: number }>(
      `/api/v1/mcps/${encodeURIComponent(id)}`,
      {
        method: 'PATCH',
        body: JSON.stringify(req),
      }
    );
  }

  async deleteMcpIntegration(id: string): Promise<{ ok: boolean; deleted: string; seq: number }> {
    return this.request<{ ok: boolean; deleted: string; seq: number }>(
      `/api/v1/mcps/${encodeURIComponent(id)}`,
      { method: 'DELETE' }
    );
  }

  async startIntegrationLogin(
    id: string,
    req: StartProviderLoginRequest = {}
  ): Promise<{ login: ProviderLoginSession }> {
    return this.request<{ login: ProviderLoginSession }>(
      `/api/v1/integrations/${encodeURIComponent(id)}/login`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async getIntegrationLogin(id: string): Promise<{
    integration: ProviderIntegration;
    login: ProviderLoginSession | null;
  }> {
    return this.request<{
      integration: ProviderIntegration;
      login: ProviderLoginSession | null;
    }>(`/api/v1/integrations/${encodeURIComponent(id)}/login`);
  }

  async sendIntegrationLoginInput(id: string, input: string): Promise<{ ok: boolean }> {
    return this.request<{ ok: boolean }>(
      `/api/v1/integrations/${encodeURIComponent(id)}/login/input`,
      {
        method: 'POST',
        body: JSON.stringify({ input }),
      }
    );
  }

  async cancelIntegrationLogin(id: string): Promise<{ ok: boolean }> {
    return this.request<{ ok: boolean }>(
      `/api/v1/integrations/${encodeURIComponent(id)}/login/cancel`,
      { method: 'POST' }
    );
  }

  async openIntegrationLoginBrowser(id: string): Promise<{ ok: boolean; url: string }> {
    return this.request<{ ok: boolean; url: string }>(
      `/api/v1/integrations/${encodeURIComponent(id)}/login/open-browser`,
      { method: 'POST' }
    );
  }

  async setIntegrationCredentials(
    id: string,
    req: SetProviderCredentialsRequest
  ): Promise<{ integration: ProviderIntegration; seq: number }> {
    return this.request<{ integration: ProviderIntegration; seq: number }>(
      `/api/v1/integrations/${encodeURIComponent(id)}/credentials`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async verifyIntegration(
    id: string
  ): Promise<{ integration: ProviderIntegration; seq: number }> {
    return this.request<{ integration: ProviderIntegration; seq: number }>(
      `/api/v1/integrations/${encodeURIComponent(id)}/verify`,
      { method: 'POST' }
    );
  }

  async logoutIntegration(
    id: string
  ): Promise<{ integration: ProviderIntegration; seq: number }> {
    return this.request<{ integration: ProviderIntegration; seq: number }>(
      `/api/v1/integrations/${encodeURIComponent(id)}/logout`,
      { method: 'POST' }
    );
  }

  async setAgentIntegration(
    agentId: string,
    integrationId: string | null,
    restartTmux = true
  ): Promise<{ ok: boolean; agent: AgentSessionSpec; seq: number }> {
    return this.request<{ ok: boolean; agent: AgentSessionSpec; seq: number }>(
      `/api/v1/agents/${encodeURIComponent(agentId)}/integration`,
      {
        method: 'PATCH',
        body: JSON.stringify({
          integration_id: integrationId,
          restart_tmux: restartTmux,
        }),
      }
    );
  }

  async setAgentTransport(
    agentId: string,
    transport: 'acp' | 'tmux'
  ): Promise<{ ok: boolean; agent: AgentSessionSpec; seq: number }> {
    return this.request<{ ok: boolean; agent: AgentSessionSpec; seq: number }>(
      `/api/v1/agents/${encodeURIComponent(agentId)}/transport`,
      {
        method: 'POST',
        body: JSON.stringify({ transport }),
      }
    );
  }

  /** `infraId`: the peer machine the account lives on (omit for this daemon). */
  async syncIntegrationSessions(
    integrationId: string,
    setAsDefault = true,
    restartTmux = true,
    infraId: string | null = null
  ): Promise<{
    ok: boolean;
    integration: ProviderIntegration;
    updated_count: number;
    updated_agent_ids: string[];
    /** Sessions already on this account, left untouched (absent from older daemons). */
    already_on_count?: number;
    seq: number;
  }> {
    return this.request<{
      ok: boolean;
      integration: ProviderIntegration;
      updated_count: number;
      updated_agent_ids: string[];
      already_on_count?: number;
      seq: number;
    }>(
      `/api/v1/integrations/${encodeURIComponent(integrationId)}/apply-sessions` +
        (infraId ? `?infra_id=${encodeURIComponent(infraId)}` : ''),
      {
        method: 'POST',
        body: JSON.stringify({
          set_as_default: setAsDefault,
          restart_tmux: restartTmux,
        }),
      }
    );
  }

  // --------------------------------------------------------------------------
  // GitHub / GitLab Repositories & Project Git Operations
  // --------------------------------------------------------------------------

  async createProjectDirect(
    req: CreateProjectRequest
  ): Promise<{ project: Project; seq: number }> {
    return this.request<{ project: Project; seq: number }>('/api/v1/projects', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async listIntegrationRepos(integrationId: string): Promise<GitRepoSummary[]> {
    const data = await this.request<{ repos: GitRepoSummary[] }>(
      `/api/v1/integrations/${encodeURIComponent(integrationId)}/repos`
    );
    return data.repos ?? [];
  }

  async createIntegrationRepo(
    integrationId: string,
    req: CreateRemoteRepoRequest
  ): Promise<{ repo: GitRepoSummary }> {
    return this.request<{ repo: GitRepoSummary }>(
      `/api/v1/integrations/${encodeURIComponent(integrationId)}/repos`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async projectWorkspaceInfo(
    projectId: string,
    subpath?: string
  ): Promise<ProjectWorkspaceInfo> {
    const qs = subpath ? `?subpath=${encodeURIComponent(subpath)}` : '';
    return this.request<ProjectWorkspaceInfo>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/info${qs}`
    );
  }

  async projectCodeOverview(
    projectId: string,
    repoId?: string | null
  ): Promise<ProjectCodeOverview> {
    const qs = repoId ? `?repo=${encodeURIComponent(repoId)}` : '';
    return this.request<ProjectCodeOverview>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/code${qs}`
    );
  }

  async projectCodeDiff(
    projectId: string,
    subpath: string,
    opts?: { repo?: string | null; scope?: 'working' | 'commit'; sha?: string | null }
  ): Promise<CodeFileDiffResponse> {
    const params = new URLSearchParams({ subpath });
    if (opts?.repo) params.set('repo', opts.repo);
    if (opts?.scope) params.set('scope', opts.scope);
    if (opts?.sha) params.set('sha', opts.sha);
    return this.request<CodeFileDiffResponse>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/code/diff?${params.toString()}`
    );
  }

  async projectReadFile(
    projectId: string,
    subpath: string,
    repoId?: string | null
  ): Promise<FilePreviewResponse> {
    const params = new URLSearchParams({ subpath });
    if (repoId) params.set('repo', repoId);
    return this.request<FilePreviewResponse>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/fs/file?${params.toString()}`
    );
  }

  async notesList(projectId?: string | null): Promise<NotesTreeResponse> {
    const qs = projectId ? `?project_id=${encodeURIComponent(projectId)}` : '';
    return this.request<NotesTreeResponse>(`/api/v1/notes${qs}`);
  }

  async notesReadFile(path: string, projectId?: string | null): Promise<NoteFileResponse> {
    const params = new URLSearchParams({ path });
    if (projectId) params.set('project_id', projectId);
    return this.request<NoteFileResponse>(`/api/v1/notes/file?${params.toString()}`);
  }

  async notesWriteFile(
    path: string,
    content: string,
    projectId?: string | null,
    baseVersion?: number | null
  ): Promise<NoteFileResponse> {
    const payload: Record<string, unknown> = {
      project_id: projectId || null,
      path,
      content,
    };
    if (typeof baseVersion === 'number' && Number.isFinite(baseVersion)) {
      payload.base_version = baseVersion;
    }
    return this.request<NoteFileResponse>('/api/v1/notes/file', {
      method: 'PUT',
      body: JSON.stringify(payload),
    });
  }

  async notesCreateFolder(path: string, projectId?: string | null): Promise<NoteTreeEntry> {
    return this.request<NoteTreeEntry>('/api/v1/notes/folder', {
      method: 'POST',
      body: JSON.stringify({
        project_id: projectId || null,
        path,
      }),
    });
  }

  async getSpecFlowState(projectId?: string | null): Promise<SpecFlowStateResponse> {
    const qs = projectId ? `?project_id=${encodeURIComponent(projectId)}` : '';
    return this.request<SpecFlowStateResponse>(`/api/v1/specflow/state${qs}`);
  }

  async putSpecFlowState(
    state: SpecFlowState,
    projectId?: string | null,
    baseRevision?: number | null
  ): Promise<SpecFlowStateResponse> {
    const payload: Record<string, unknown> = {
      project_id: projectId || null,
      state,
    };
    if (typeof baseRevision === 'number' && Number.isFinite(baseRevision)) {
      payload.base_revision = baseRevision;
    }
    return this.request<SpecFlowStateResponse>('/api/v1/specflow/state', {
      method: 'PUT',
      body: JSON.stringify(payload),
    });
  }

  async mutateSpecFlowComment(
    req: SpecFlowCommentMutationRequest
  ): Promise<{ ok: boolean; comment: SpecFlowCommentCard; revision?: number }> {
    return this.request<{ ok: boolean; comment: SpecFlowCommentCard; revision?: number }>(
      '/api/v1/specflow/comments',
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async saveSpecFlowMemory(
    req: SpecFlowMemorySaveRequest
  ): Promise<{ ok: boolean; memory: SpecFlowDomainMemory; revision?: number }> {
    return this.request<{ ok: boolean; memory: SpecFlowDomainMemory; revision?: number }>(
      '/api/v1/specflow/memory',
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async getSpecFlowContext(
    specPath: string,
    projectId?: string | null
  ): Promise<SpecFlowContextResponse> {
    const params = new URLSearchParams({ spec_path: specPath });
    if (projectId) params.set('project_id', projectId);
    return this.request<SpecFlowContextResponse>(`/api/v1/specflow/context?${params.toString()}`);
  }

  async putSpecFlowContext(
    req: SpecFlowContextWriteRequest
  ): Promise<SpecFlowContextResponse> {
    return this.request<SpecFlowContextResponse>('/api/v1/specflow/context', {
      method: 'PUT',
      body: JSON.stringify(req),
    });
  }

  async listSpecFlowTasks(
    projectId?: string | null,
    specPath?: string | null
  ): Promise<SpecFlowTasksResponse> {
    const params = new URLSearchParams();
    if (projectId) params.set('project_id', projectId);
    if (specPath) params.set('spec_path', specPath);
    const qs = params.toString() ? `?${params.toString()}` : '';
    return this.request<SpecFlowTasksResponse>(`/api/v1/specflow/tasks${qs}`);
  }

  async launchSpecFlowTask(req: LaunchExplorationTaskRequest): Promise<{
    ok: boolean;
    task: SpecFlowTask;
    dispatched: boolean;
    dispatch_warning?: string | null;
    revision?: number;
  }> {
    return this.request('/api/v1/specflow/tasks', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async specFlowTaskAction(
    taskId: string,
    req: SpecFlowTaskActionRequest
  ): Promise<{
    ok: boolean;
    task: SpecFlowTask;
    next_task?: SpecFlowTask | null;
    revision?: number;
  }> {
    return this.request(`/api/v1/specflow/tasks/${encodeURIComponent(taskId)}/action`, {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async spawnAgentDirect(
    req: SpawnAgentRequest
  ): Promise<{ agent: AgentSessionSpec; seq?: number }> {
    // Allow up to 120s so isolated git worktree creation & runtime startup on heavily loaded
    // hosts (or federated peers) finish cleanly instead of aborting early and stranding the UI.
    return this.request<{ agent: AgentSessionSpec; seq?: number }>(
      '/api/v1/agents',
      {
        method: 'POST',
        body: JSON.stringify(req),
      },
      120_000
    );
  }

  async notesDeleteEntry(path: string, projectId?: string | null): Promise<void> {
    const params = new URLSearchParams({ path });
    if (projectId) params.set('project_id', projectId);
    await this.request(`/api/v1/notes/entry?${params.toString()}`, {
      method: 'DELETE',
    });
  }

  async notesMoveEntry(
    fromPath: string,
    toFolder: string,
    projectId?: string | null
  ): Promise<NoteTreeEntry> {
    return this.request<NoteTreeEntry>('/api/v1/notes/move', {
      method: 'POST',
      body: JSON.stringify({
        project_id: projectId || null,
        from_path: fromPath,
        to_folder: toFolder,
      }),
    });
  }

  async notesHistory(path: string, projectId?: string | null): Promise<NoteHistoryResponse> {
    const params = new URLSearchParams({ path });
    if (projectId) params.set('project_id', projectId);
    return this.request<NoteHistoryResponse>(`/api/v1/notes/history?${params.toString()}`);
  }

  async notesCheckpoint(payload: {
    project_id?: string | null;
    path: string;
    session_name: string;
    session_id?: string | null;
    runtime?: string | null;
  }): Promise<NoteFileResponse> {
    return this.request<NoteFileResponse>('/api/v1/notes/checkpoint', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  async notesUndo(path: string, projectId?: string | null): Promise<NoteFileResponse> {
    return this.request<NoteFileResponse>('/api/v1/notes/undo', {
      method: 'POST',
      body: JSON.stringify({
        project_id: projectId || null,
        path,
      }),
    });
  }

  async notesRestore(
    path: string,
    versionId: string,
    projectId?: string | null
  ): Promise<NoteFileResponse> {
    return this.request<NoteFileResponse>('/api/v1/notes/restore', {
      method: 'POST',
      body: JSON.stringify({
        project_id: projectId || null,
        path,
        version_id: versionId,
      }),
    });
  }

  async exportNotesKeep(
    projectId?: string | null,
    path?: string | null
  ): Promise<{
    ok: boolean;
    format?: string;
    project_id?: string | null;
    notes: Array<{
      title: string;
      rel_path?: string;
      text_content?: string;
      content?: string;
      labels?: string[];
      updated_at?: string | null;
    }>;
    exported_at?: string;
    [key: string]: unknown;
  }> {
    const params = new URLSearchParams();
    if (projectId) params.set('project_id', projectId);
    if (path) params.set('path', path);
    const qs = params.toString() ? `?${params.toString()}` : '';
    return this.request(`/api/v1/notes/export/keep${qs}`);
  }

  async syncNotesGoogleDrive(req: {
    project_id?: string | null;
    direction?: 'push' | 'pull' | 'both' | string;
    folder_name?: string | null;
    access_token?: string | null;
  } = {}): Promise<{
    ok: boolean;
    synced_files?: number;
    pushed?: number;
    pulled?: number;
    folder_id?: string | null;
    message?: string | null;
    [key: string]: unknown;
  }> {
    return this.request('/api/v1/notes/sync/google-drive', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async projectGitStatus(projectId: string): Promise<GitStatusResponse> {
    return this.request<GitStatusResponse>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/git/status`
    );
  }

  async projectGitInit(
    projectId: string,
    setup: ProjectGitSetup
  ): Promise<{ project: Project; operation: GitOperationResponse; seq: number }> {
    return this.request<{ project: Project; operation: GitOperationResponse; seq: number }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/git/init`,
      {
        method: 'POST',
        body: JSON.stringify(setup),
      }
    );
  }

  async projectGitFetch(
    projectId: string,
    req: GitFetchRequest = {}
  ): Promise<{ operation: GitOperationResponse; seq: number }> {
    return this.request<{ operation: GitOperationResponse; seq: number }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/git/fetch`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async projectGitPull(
    projectId: string,
    req: GitPullRequest = {}
  ): Promise<{ operation: GitOperationResponse; seq: number }> {
    return this.request<{ operation: GitOperationResponse; seq: number }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/git/pull`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async projectGitPush(
    projectId: string,
    req: GitPushRequest = {}
  ): Promise<{ operation: GitOperationResponse; seq: number }> {
    return this.request<{ operation: GitOperationResponse; seq: number }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/git/push`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async switchProjectGitAccount(
    projectId: string,
    req: {
      integration_id: string;
      scope?: 'project' | 'repo' | 'global' | string | null;
      resource_id?: string | null;
      remote_url?: string | null;
      configure_credential_helper?: boolean;
    }
  ): Promise<{
    ok: boolean;
    project?: Project;
    status?: GitStatusResponse;
    integration_id?: string | null;
    message?: string | null;
    seq?: number;
  }> {
    return this.request(`/api/v1/projects/${encodeURIComponent(projectId)}/git/account`, {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  // --------------------------------------------------------------------------
  // Session Limits (Subscriptions) & Unified API Spend Bar
  // --------------------------------------------------------------------------

  async getUsageSummary(): Promise<UsageSummaryResponse> {
    return this.request<UsageSummaryResponse>('/api/v1/usage/summary', undefined, 10_000);
  }

  async refreshUsageSummary(): Promise<UsageSummaryResponse> {
    return this.request<UsageSummaryResponse>(
      '/api/v1/usage/refresh',
      {
        method: 'POST',
      },
      10_000
    );
  }

  async recordUsage(
    req: RecordUsageRequest
  ): Promise<{ summary: UsageSummaryResponse; seq: number }> {
    return this.request<{ summary: UsageSummaryResponse; seq: number }>('/api/v1/usage/record', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async updateUsageConfig(req: UpdateUsageConfigRequest): Promise<UsageSummaryResponse> {
    return this.request<UsageSummaryResponse>('/api/v1/usage/config', {
      method: 'PUT',
      body: JSON.stringify(req),
    });
  }

  // --------------------------------------------------------------------------
  // Project Orchestrator & Inter-Session Routing
  // --------------------------------------------------------------------------

  async spawnProjectOrchestrator(
    projectId: string,
    body: {
      runtime?: string | { custom: string };
      name?: string;
      integration_id?: string | null;
      force_new?: boolean;
      extra_instructions?: string;
    } = {}
  ): Promise<{ ok: boolean; agent: AgentSessionSpec; already_existed: boolean; seq: number }> {
    return this.request<{
      ok: boolean;
      agent: AgentSessionSpec;
      already_existed: boolean;
      seq: number;
    }>(`/api/v1/projects/${encodeURIComponent(projectId)}/orchestrator/spawn`, {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }

  async listOrchestratorSessions(projectId: string): Promise<{
    project_id: string;
    sessions: Array<{
      entity_id: string;
      name: string;
      role: string;
      runtime: string;
      status: string;
      is_orchestrator: boolean;
      tmux_session: string;
      clawtree_session?: string | null;
      recent_preview?: string | null;
    }>;
  }> {
    return this.request(`/api/v1/projects/${encodeURIComponent(projectId)}/orchestrator/sessions`);
  }

  async orchestratorSend(
    projectId: string,
    payload: {
      target: string;
      prompt: string;
      from_orchestrator_id?: string | null;
      note_path?: string | null;
      allow_orchestrator_target?: boolean;
      mode?: 'queue' | 'steer';
    }
  ): Promise<{ ok: boolean; routed: Record<string, unknown>; seq: number }> {
    return this.request(`/api/v1/projects/${encodeURIComponent(projectId)}/orchestrator/send`, {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  // --------------------------------------------------------------------------
  // Project VMs & Persistent Interactive VM Terminals
  // --------------------------------------------------------------------------

  async listProjectVms(projectId: string): Promise<ProjectVmTarget[]> {
    const data = await this.request<{ vms: ProjectVmTarget[] }>(
      `/api/v1/projects/${encodeURIComponent(projectId)}/vms`
    );
    return data.vms ?? [];
  }

  async listVmTerminals(projectId?: string | null): Promise<VmTerminalSession[]> {
    const q = projectId ? `?project_id=${encodeURIComponent(projectId)}` : '';
    const data = await this.request<{ terminals: VmTerminalSession[] }>(`/api/v1/terminals${q}`);
    return data.terminals ?? [];
  }

  async createVmTerminal(req: CreateVmTerminalRequest): Promise<VmTerminalSession> {
    const data = await this.request<{ terminal: VmTerminalSession }>('/api/v1/terminals', {
      method: 'POST',
      body: JSON.stringify(req),
    });
    return data.terminal;
  }

  async closeVmTerminal(id: string): Promise<{ ok: boolean; closed: boolean }> {
    return this.request<{ ok: boolean; closed: boolean }>(
      `/api/v1/terminals/${encodeURIComponent(id)}`,
      { method: 'DELETE' }
    );
  }

  // --------------------------------------------------------------------------
  // Built-In Desktop Browser Preview Tabs (core.browser extension + MCP)
  // --------------------------------------------------------------------------

  async listBrowserTabs(projectId?: string | null): Promise<BrowserPreviewTab[]> {
    const q = projectId ? `?project_id=${encodeURIComponent(projectId)}` : '';
    const data = await this.request<{ tabs: BrowserPreviewTab[] }>(`/api/v1/browser/tabs${q}`);
    return data.tabs ?? [];
  }

  async openBrowserTab(payload: {
    url: string;
    title?: string;
    tab_id?: string;
    project_id?: string | null;
    viewport?: 'desktop' | 'tablet' | 'mobile';
    focus?: boolean;
  }): Promise<{ ok: boolean; tab: BrowserPreviewTab }> {
    return this.request<{ ok: boolean; tab: BrowserPreviewTab }>('/api/v1/browser/tabs', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  async closeBrowserTab(id: string): Promise<{ ok: boolean; closed: boolean }> {
    return this.request<{ ok: boolean; closed: boolean }>(
      `/api/v1/browser/tabs/${encodeURIComponent(id)}`,
      { method: 'DELETE' }
    );
  }

  // --------------------------------------------------------------------------
  // Integrated VS Code Workspace & Branch-Approval Code Review Pipeline
  // --------------------------------------------------------------------------

  async getVsCodeStatus(
    projectId?: string | null,
    path?: string | null,
    theme?: 'dark' | 'light' | null
  ): Promise<VsCodeStatusResponse> {
    const params = new URLSearchParams();
    if (projectId) params.set('project_id', projectId);
    if (path) params.set('path', path);
    if (theme) params.set('theme', theme);
    const qs = params.toString() ? `?${params.toString()}` : '';
    return this.request<VsCodeStatusResponse>(`/api/v1/vscode/status${qs}`);
  }

  async startVsCodeWeb(
    projectId?: string | null,
    path?: string | null,
    theme?: 'dark' | 'light' | null
  ): Promise<VsCodeStatusResponse> {
    return this.request<VsCodeStatusResponse>('/api/v1/vscode/web/start', {
      method: 'POST',
      body: JSON.stringify({
        project_id: projectId ?? undefined,
        path: path ?? undefined,
        theme: theme ?? undefined,
      }),
    });
  }

  async openInVsCode(payload: {
    project_id?: string | null;
    path?: string | null;
    file?: string | null;
    line?: number | null;
    mode?: 'desktop' | 'web';
  }): Promise<{
    ok: boolean;
    launched?: boolean;
    target_path?: string;
    file?: string | null;
    vscode_uri?: string | null;
    web_url?: string | null;
    error?: string;
  }> {
    return this.request('/api/v1/vscode/open', {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  async submitCodeReview(
    req: SubmitCodeReviewRequest
  ): Promise<{ ok: boolean; approval: ApprovalItem; seq: number }> {
    return this.request('/api/v1/code-reviews', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async getApprovalDiff(
    approvalId: string,
    file?: string | null
  ): Promise<{ ok: boolean; approval_id: string; file?: string | null; diff: string }> {
    const qs = file ? `?file=${encodeURIComponent(file)}` : '';
    return this.request(`/api/v1/approvals/${encodeURIComponent(approvalId)}/diff${qs}`);
  }

  async decideApprovalDirect(
    approvalId: string,
    decision: DecideApprovalRequest
  ): Promise<{ approval: ApprovalItem; seq: number }> {
    return this.request(`/api/v1/approvals/${encodeURIComponent(approvalId)}/decide`, {
      method: 'POST',
      body: JSON.stringify(decision),
    });
  }

  async setProjectPipelineMode(
    projectId: string,
    mode: 'direct' | 'branch_approval'
  ): Promise<{
    ok: boolean;
    project: Project;
    mode: 'direct' | 'branch_approval';
    updated_sessions: number;
    branch_transition?: {
      action: 'isolated' | 'returned' | 'kept' | 'skipped' | string;
      previous_branch?: string | null;
      current_branch?: string | null;
      base_branch?: string | null;
      deleted_empty_branch?: boolean;
      unmerged_commits_on_previous?: number | null;
      notice?: string | null;
    };
    seq: number;
  }> {
    return this.request(`/api/v1/projects/${encodeURIComponent(projectId)}/pipeline-mode`, {
      method: 'PUT',
      body: JSON.stringify({ mode }),
    });
  }

  // --------------------------------------------------------------------------
  // Managed Infras (metrodeck-infra), 1-Button Host PC Mode, Multi-Infra & Storage Sync
  // --------------------------------------------------------------------------

  async getLocalInfra(): Promise<LocalInfraStatusResponse> {
    return this.request<LocalInfraStatusResponse>('/api/v1/local-infra', undefined, 6_000);
  }

  async updateLocalInfra(req: UpdateLocalInfraRequest): Promise<LocalInfraStatusResponse> {
    return this.request<LocalInfraStatusResponse>('/api/v1/local-infra', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async setupLocalTailscale(req: SetupTailscaleRequest = {}): Promise<SetupTailscaleResponse> {
    return this.request<SetupTailscaleResponse>('/api/v1/local-infra/tailscale/setup', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async setupInfraTailscale(
    id: string,
    req: SetupTailscaleRequest = {}
  ): Promise<SetupTailscaleResponse> {
    return this.request<SetupTailscaleResponse>(
      `/api/v1/infras/${encodeURIComponent(id)}/tailscale/setup`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async setupLocalNetbird(req: SetupNetbirdRequest = {}): Promise<SetupNetbirdResponse> {
    return this.request<SetupNetbirdResponse>('/api/v1/local-infra/netbird/setup', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async setupInfraNetbird(
    id: string,
    req: SetupNetbirdRequest = {}
  ): Promise<SetupNetbirdResponse> {
    return this.request<SetupNetbirdResponse>(
      `/api/v1/infras/${encodeURIComponent(id)}/netbird/setup`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      }
    );
  }

  async listManagedInfrasDetailed(signal?: AbortSignal): Promise<{
    infras: ManagedInfraSpec[];
    resolved_endpoints: Record<
      string,
      { url: string; kind: 'tailscale' | 'netbird' | 'lan' | 'public' | 'localhost'; online: boolean }
    >;
  }> {
    const data = await this.request<{
      infras?: ManagedInfraSpec[];
      resolved_endpoints?: Record<
        string,
        { url: string; kind: 'tailscale' | 'netbird' | 'lan' | 'public' | 'localhost'; online: boolean }
      >;
    }>('/api/v1/infras', signal ? { signal } : undefined, 6_000);
    return {
      infras: data.infras ?? [],
      resolved_endpoints: data.resolved_endpoints ?? {},
    };
  }

  async listManagedInfras(): Promise<ManagedInfraSpec[]> {
    const data = await this.listManagedInfrasDetailed();
    return data.infras;
  }

  async connectInfra(
    req: ConnectInfraRequest
  ): Promise<{ ok: boolean; infra: ManagedInfraSpec; probe?: Record<string, unknown>; seq: number }> {
    return this.request('/api/v1/infras/connect', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async installInfraSsh(req: InstallInfraSshRequest): Promise<{
    ok: boolean;
    infra: ManagedInfraSpec;
    install_output?: string;
    install_command?: string;
    pairing_token?: string | null;
    tailscale_auth_url?: string | null;
    tailscale_advertised_subnet?: string | null;
    tailscale_needs_sudo_password?: boolean;
    netbird_auth_url?: string | null;
    netbird_needs_sudo_password?: boolean;
    probe?: Record<string, unknown>;
    seq: number;
  }> {
    return this.request('/api/v1/infras/install/ssh', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async installInfraProvider(req: InstallInfraProviderRequest): Promise<{
    ok: boolean;
    infra: ManagedInfraSpec;
    provider_status?: string;
    cloud_init?: string;
    pairing_token?: string | null;
    seq: number;
  }> {
    return this.request('/api/v1/infras/install/provider', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async deleteManagedInfra(id: string): Promise<{ ok: boolean; deleted: boolean }> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  async patchManagedInfra(
    id: string,
    patch: {
      name?: string;
      endpoint?: string;
      endpoints?: InfraEndpointCandidate[];
      connectivity?: InfraConnectivityMode;
      mode?: ManagedInfraMode;
      auth_mode?: InfraAuthMode;
      allocation_mode?: SessionAllocationMode;
      strict_mode?: boolean;
      ssh_target?: string | null;
      ssh_port?: number | null;
      ssh_secret_id?: string | null;
      tags?: string[];
      metadata?: Record<string, string>;
      [key: string]: unknown;
    }
  ): Promise<{ ok: boolean; infra: ManagedInfraSpec; seq?: number }> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(patch),
    });
  }

  async retryManagedInfraInstall(
    id: string,
    req: {
      ssh_target?: string | null;
      ssh_port?: number | null;
      ssh_secret_id?: string | null;
      ssh_password?: string | null;
      sudo_password?: string | null;
      ssh_private_key?: string | null;
      enable_tailscale?: boolean;
      tailscale_auth_key?: string | null;
      [key: string]: unknown;
    } = {}
  ): Promise<{
    ok: boolean;
    infra: ManagedInfraSpec;
    install_output?: string;
    install_command?: string;
    error?: string | null;
    seq?: number;
  }> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}/retry-install`, {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async getManagedInfraAudit(id: string): Promise<{
    ok: boolean;
    infra_id?: string;
    events?: Array<Record<string, unknown>>;
    entries?: Array<Record<string, unknown>>;
    summary?: Record<string, unknown>;
    [key: string]: unknown;
  }> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}/audit`);
  }

  async getStackTopology(
    includeLiveEnvs = true,
    projectId?: string | null
  ): Promise<{
    ok?: boolean;
    generated_at?: string;
    stations?: Array<Record<string, unknown>>;
    infras?: ManagedInfraSpec[];
    hosts?: HostSpec[];
    projects?: Project[];
    agents?: AgentSessionSpec[];
    nodes?: Array<Record<string, unknown>>;
    edges?: Array<Record<string, unknown>>;
    [key: string]: unknown;
  }> {
    const params = new URLSearchParams();
    params.set('include_live_envs', includeLiveEnvs ? 'true' : 'false');
    if (projectId) params.set('project_id', projectId);
    return this.request(`/api/v1/stack/topology?${params.toString()}`);
  }

  async probeManagedInfra(
    id: string
  ): Promise<{
    ok: boolean;
    infra: ManagedInfraSpec;
    probed_endpoint?: string | null;
    probe_error?: string | null;
    info?: Record<string, unknown>;
    telemetry?: Record<string, unknown>;
    daemon_version?: string;
    update_recommended?: boolean;
  }> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}/probe`, {
      method: 'POST',
    });
  }

  async triggerInfraUpdate(
    id: string,
    payload: {
      target_version?: string | null;
      release_url?: string | null;
      auto_restart?: boolean;
      dry_run?: boolean;
      prefer_ssh_push?: boolean;
    } = {}
  ): Promise<{
    ok: boolean;
    method?: string;
    result?: {
      current_version?: string;
      target_version?: string | null;
      available_version?: string | null;
      status?: string;
      updated?: boolean;
      restart_scheduled?: boolean;
      rollback_supported?: boolean;
      message?: string;
    };
  }> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}/update`, {
      method: 'POST',
      body: JSON.stringify(payload),
    });
  }

  async listInfraEnvironments(id: string): Promise<{
    ok: boolean;
    infra_id: string;
    name?: string;
    mode?: string;
    allocation_mode?: string;
    environments: Array<{
      id: string;
      name: string;
      driver?: string;
      allocation_mode?: string;
      status?: string;
      endpoint?: string | null;
      resource_pool?: string | null;
    }>;
    warning?: string;
  }> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}/environments`);
  }

  async infraPowerAction(
    id: string,
    action: string,
    payload: Record<string, unknown> = {}
  ): Promise<{ ok: boolean; result?: unknown; error?: string }> {
    return this.request(
      `/api/v1/infras/${encodeURIComponent(id)}/power/${encodeURIComponent(action)}`,
      {
        method: 'POST',
        body: JSON.stringify(payload),
      }
    );
  }

  async getInfraRemoteConfig(id: string): Promise<Record<string, unknown>> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}/remote-config`);
  }

  async putInfraRemoteConfig(
    id: string,
    config: Record<string, unknown>
  ): Promise<Record<string, unknown>> {
    return this.request(`/api/v1/infras/${encodeURIComponent(id)}/remote-config`, {
      method: 'PUT',
      body: JSON.stringify(config),
    });
  }

  async updateProjectInfras(
    projectId: string,
    req: UpdateProjectInfrasRequest
  ): Promise<{ project: Project; seq: number }> {
    return this.request(`/api/v1/projects/${encodeURIComponent(projectId)}/infras`, {
      method: 'PUT',
      body: JSON.stringify(req),
    });
  }

  async getStorageStatus(): Promise<StorageStatusResponse> {
    return this.request<StorageStatusResponse>('/api/v1/storage/status', undefined, 10_000);
  }

  async migrateStorage(req: MigrateStorageRequest): Promise<{
    ok: boolean;
    config: StorageStatusResponse['config'];
    message?: string | null;
  }> {
    return this.request('/api/v1/storage/migrate', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async syncStorageNow(): Promise<{
    ok: boolean;
    config: StorageStatusResponse['config'];
    message?: string | null;
  }> {
    return this.request('/api/v1/storage/sync', {
      method: 'POST',
    });
  }

  async restoreStorage(): Promise<{
    ok: boolean;
    restored_projects: number;
    restored_tasks: number;
    restored_infras: number;
  }> {
    return this.request('/api/v1/storage/restore', {
      method: 'POST',
    });
  }

  // --------------------------------------------------------------------------
  // Extensions v2 (Core & Custom Extensions, MCP, Vault Secrets, Test Run)
  // --------------------------------------------------------------------------

  async listExtensions(): Promise<{
    installed: ExtensionPackage[];
    catalog: ExtensionCatalogItem[];
    incompatible_count?: number;
    daemon_supported_apis?: string[];
  }> {
    const data = await this.request<{
      installed?: ExtensionPackage[];
      catalog?: ExtensionCatalogItem[];
      incompatible_count?: number;
      daemon_supported_apis?: string[];
    }>('/api/v1/extensions');
    return {
      installed: data.installed ?? [],
      catalog: data.catalog ?? [],
      incompatible_count: data.incompatible_count ?? 0,
      daemon_supported_apis: data.daemon_supported_apis ?? [],
    };
  }

  async getUpdateCompatibility(): Promise<{
    ok: boolean;
    daemon_supported_apis: string[];
    report: CompatibilityReconciliationResult;
  }> {
    return this.request('/api/v1/system/update/compatibility');
  }

  async simulateUpdateCompatibility(req: SimulateCompatibilityRequest): Promise<{
    ok: boolean;
    daemon_supported_apis: string[];
    report: CompatibilityReconciliationResult;
  }> {
    return this.request('/api/v1/system/update/compatibility/simulate', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async runCompatibilitySelfTest(): Promise<{
    ok: boolean;
    self_test: CompatibilitySelfTestReport;
  }> {
    return this.request('/api/v1/system/update/compatibility/self-test', {
      method: 'POST',
      body: JSON.stringify({}),
    });
  }

  async reconcileExtensions(): Promise<{
    ok: boolean;
    report: CompatibilityReconciliationResult;
  }> {
    return this.request('/api/v1/extensions/reconcile', {
      method: 'POST',
    });
  }

  async previewExtensionSource(
    req: import('@/types/protocol').PreviewExtensionSourceRequest
  ): Promise<import('@/types/protocol').PreviewExtensionSourceResponse> {
    return this.request('/api/v1/extensions/preview', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async installExtension(
    req: InstallExtensionRequest
  ): Promise<{ ok: boolean; extension: ExtensionPackage; seq: number }> {
    return this.request('/api/v1/extensions', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async updateExtension(
    id: string,
    req: UpdateExtensionRequest
  ): Promise<{ ok: boolean; extension: ExtensionPackage; seq: number }> {
    return this.request(`/api/v1/extensions/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(req),
    });
  }

  async deleteExtension(id: string): Promise<{ ok: boolean; deleted_id: string; seq: number }> {
    return this.request(`/api/v1/extensions/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  async upgradeExtension(id: string): Promise<{
    ok: boolean;
    upgraded: boolean;
    previous_version: string;
    version: string;
    extension: ExtensionPackage;
  }> {
    return this.request(`/api/v1/extensions/${encodeURIComponent(id)}/upgrade`, {
      method: 'POST',
    });
  }

  async upgradeAllExtensions(): Promise<{
    ok: boolean;
    upgraded_count: number;
    upgraded: Array<{ id: string; name: string; from: string; to: string }>;
    errors: Array<{ id: string; error?: string }>;
  }> {
    return this.request('/api/v1/extensions/upgrade-all', {
      method: 'POST',
    });
  }

  async discoverExtension(
    id: string
  ): Promise<{ ok: boolean; extension: ExtensionPackage; seq: number }> {
    return this.request(`/api/v1/extensions/${encodeURIComponent(id)}/discover`, {
      method: 'POST',
    });
  }

  async testExtensionAction(
    id: string,
    req: TestExtensionActionRequest
  ): Promise<{
    ok: boolean;
    action?: string;
    result?: unknown;
    awaiting_review?: boolean;
    approval_id?: string | null;
  }> {
    return this.request(`/api/v1/extensions/${encodeURIComponent(id)}/test`, {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async deleteTool(name: string): Promise<{ ok: boolean; deleted: string; seq: number }> {
    return this.request(`/api/v1/tools/${encodeURIComponent(name)}`, {
      method: 'DELETE',
    });
  }

  async deletePermission(id: string): Promise<{ ok: boolean; deleted: string; seq: number }> {
    return this.request(`/api/v1/permissions/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  // --------------------------------------------------------------------------
  // Setup Sync Profile, Linked Accounts & Desktop <-> Android Settings Sync
  // --------------------------------------------------------------------------

  async getAccountProfile(): Promise<AccountProfileResponse> {
    return this.request<AccountProfileResponse>('/api/v1/account/profile', undefined, 10_000);
  }

  async completeOnboarding(
    req: CompleteOnboardingRequest
  ): Promise<{ ok: boolean; profile: SetupSyncProfile; android_sync_uri: string }> {
    return this.request('/api/v1/account/onboarding', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async linkAccount(
    req: LinkAccountRequest
  ): Promise<{ ok: boolean; account: LinkedIdentityAccount; profile: SetupSyncProfile }> {
    return this.request('/api/v1/account/link', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async unlinkAccount(
    id: string
  ): Promise<{ ok: boolean; unlinked_id: string; profile: SetupSyncProfile }> {
    return this.request(`/api/v1/account/link/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  async setPrimaryAccount(id: string): Promise<{ ok: boolean; profile: SetupSyncProfile }> {
    return this.request(`/api/v1/account/primary/${encodeURIComponent(id)}`, {
      method: 'POST',
    });
  }

  async signOutAccount(): Promise<{ ok: boolean; profile: SetupSyncProfile }> {
    return this.request('/api/v1/account/sign-out', {
      method: 'POST',
    });
  }

  async saveOAuthClientConfig(req: {
    provider: string;
    client_id: string;
    client_secret?: string | null;
    oidc_issuer_url?: string | null;
  }): Promise<{ ok: boolean; provider: string; oauth_redirect_uri: string }> {
    return this.request('/api/v1/account/oauth/config', {
      method: 'PUT',
      body: JSON.stringify(req),
    });
  }

  async startOAuthLink(req: StartOAuthLinkRequest): Promise<{
    ok: boolean;
    oauth_ready: boolean;
    provider: string;
    state?: string;
    auth_url?: string;
    redirect_uri?: string;
    browser_opened?: boolean;
    message?: string;
  }> {
    return this.request('/api/v1/account/oauth/start', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async getSetupSyncBundle(): Promise<{ ok: boolean; bundle: SetupSyncBundle }> {
    return this.request('/api/v1/account/sync-bundle');
  }

  async pushSetupSyncBundle(
    req: PushSetupSyncRequest
  ): Promise<{ ok: boolean; applied_preferences: boolean; bundle: SetupSyncBundle }> {
    return this.request('/api/v1/account/sync-bundle', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  // --------------------------------------------------------------------------
  // System Versioning, Update Checks, Self-Update, Rollback & Daemon Restart
  // --------------------------------------------------------------------------

  async getSystemVersion(): Promise<{ ok: boolean; version_info: BuildVersionInfo }> {
    return this.request('/api/v1/system/version');
  }

  async getUpdateStatus(): Promise<SystemUpdateStatusResponse> {
    return this.request('/api/v1/system/update/status');
  }

  async checkForUpdates(): Promise<SystemUpdateStatusResponse> {
    return this.request('/api/v1/system/update/check', { method: 'POST' });
  }

  async saveUpdateConfig(
    patch: UpdateConfigPatch
  ): Promise<{ ok: boolean; config: UpdateConfig }> {
    return this.request('/api/v1/system/update/config', {
      method: 'PUT',
      body: JSON.stringify(patch),
    });
  }

  async applySystemUpdate(
    req: ApplyUpdateRequest = {}
  ): Promise<{ ok: boolean; started: boolean; job: UpdateJobState }> {
    return this.request('/api/v1/system/update/apply', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async rollbackSystemUpdate(): Promise<{
    ok: boolean;
    message: string;
    restart_required: boolean;
  }> {
    return this.request('/api/v1/system/update/rollback', { method: 'POST' });
  }

  async listBranches(refresh = false): Promise<BranchesOverviewResponse> {
    const qs = refresh ? '?refresh=true' : '';
    return this.request(`/api/v1/system/branches${qs}`);
  }

  async getBranchStatus(): Promise<{
    ok: boolean;
    is_sandbox_daemon: boolean;
    sandbox_branch_name?: string | null;
    alpha_fallback_available: boolean;
    active?: ActiveBranchSession | null;
    job: BranchJobStatus;
  }> {
    return this.request('/api/v1/system/branches/status');
  }

  async activateBranch(
    req: ActivateBranchRequest
  ): Promise<{ ok: boolean; job: BranchJobStatus }> {
    return this.request('/api/v1/system/branches/activate', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async stopBranch(
    req: StopBranchRequest = {}
  ): Promise<{ ok: boolean; restored_live_alpha: boolean }> {
    return this.request('/api/v1/system/branches/stop', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async restartSystemDaemon(): Promise<{
    ok: boolean;
    restarting: boolean;
    message: string;
  }> {
    return this.request('/api/v1/system/restart', { method: 'POST' });
  }

  // --------------------------------------------------------------------------
  // Project & Cross-Project Secrets, External Managers & Optional E2EE Vault
  // --------------------------------------------------------------------------

  async listProjectSecrets(projectId?: string | null): Promise<{
    secrets: ProjectSecretSpec[];
    external_clis: ExternalSecretClis;
    e2ee_vault_backup_present: boolean;
  }> {
    const qs = projectId ? `?project_id=${encodeURIComponent(projectId)}` : '';
    const data = await this.request<{
      secrets?: ProjectSecretSpec[];
      external_clis?: ExternalSecretClis;
      e2ee_vault_backup_present?: boolean;
    }>(`/api/v1/secrets${qs}`);
    return {
      secrets: data.secrets ?? [],
      external_clis: data.external_clis ?? {
        one_password: false,
        bitwarden: false,
        hashicorp_vault: false,
        infisical: false,
      },
      e2ee_vault_backup_present: Boolean(data.e2ee_vault_backup_present),
    };
  }

  async createProjectSecret(
    req: CreateProjectSecretRequest
  ): Promise<{ ok: boolean; secret: ProjectSecretSpec; seq: number }> {
    return this.request('/api/v1/secrets', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async updateProjectSecret(
    id: string,
    req: UpdateProjectSecretRequest
  ): Promise<{ ok: boolean; secret: ProjectSecretSpec; seq: number }> {
    return this.request(`/api/v1/secrets/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(req),
    });
  }

  async deleteProjectSecret(id: string): Promise<{ ok: boolean; deleted_id: string; seq: number }> {
    return this.request(`/api/v1/secrets/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  async verifyProjectSecret(id: string): Promise<{
    ok: boolean;
    id: string;
    source: string;
    resolved_bytes?: number;
    message?: string;
    error?: string;
  }> {
    return this.request(`/api/v1/secrets/${encodeURIComponent(id)}/verify`, {
      method: 'POST',
    });
  }

  /** Resolve every stored secret / vault-backed integration on the host; optionally one backend. */
  async verifyAllSecrets(
    backend?: import('@/types/protocol').SecretAccessBackend | null
  ): Promise<import('@/types/protocol').SecretAccessCheckResponse> {
    const qs = backend ? `?backend=${encodeURIComponent(backend)}` : '';
    return this.request(`/api/v1/secrets/verify-all${qs}`, { method: 'POST' });
  }

  async getCliSessionSyncPolicy(): Promise<{
    ok: boolean;
    policy: import('@/types/protocol').CliSessionSyncPolicy;
  }> {
    return this.request('/api/v1/secrets/session-sync-policy');
  }

  async setCliSessionSyncPolicy(
    policy: Omit<import('@/types/protocol').CliSessionSyncPolicy, 'updated_at'>
  ): Promise<{ ok: boolean; policy: import('@/types/protocol').CliSessionSyncPolicy }> {
    return this.request('/api/v1/secrets/session-sync-policy', {
      method: 'PUT',
      body: JSON.stringify(policy),
    });
  }

  async exportE2eeVault(
    passphrase: string,
    copyToPortable = true
  ): Promise<{ ok: boolean; encrypted_entries: number; message: string }> {
    return this.request('/api/v1/secrets/vault/export-e2ee', {
      method: 'POST',
      body: JSON.stringify({ passphrase, copy_to_portable: copyToPortable }),
    });
  }

  async importE2eeVault(
    passphrase: string,
    path?: string | null
  ): Promise<{ ok: boolean; restored_entries: number; message: string }> {
    return this.request('/api/v1/secrets/vault/import-e2ee', {
      method: 'POST',
      body: JSON.stringify({ passphrase, path: path || null }),
    });
  }

  async getTierCapabilities(): Promise<TierCapabilitiesResponse> {
    return this.request<TierCapabilitiesResponse>('/api/v1/tiers/capabilities');
  }

  async getBitwardenStatus(): Promise<import('@/types/protocol').BitwardenStatusResponse> {
    return this.request('/api/v1/secrets/bitwarden/status');
  }

  async configureBitwarden(
    req: import('@/types/protocol').ConfigureBitwardenRequest
  ): Promise<import('@/types/protocol').BitwardenStatusResponse> {
    return this.request('/api/v1/secrets/bitwarden/configure', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async unlockBitwarden(
    req: import('@/types/protocol').UnlockBitwardenRequest
  ): Promise<import('@/types/protocol').BitwardenStatusResponse> {
    return this.request('/api/v1/secrets/bitwarden/unlock', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async disconnectBitwarden(): Promise<import('@/types/protocol').BitwardenStatusResponse> {
    return this.request('/api/v1/secrets/bitwarden/disconnect', {
      method: 'POST',
    });
  }

  async testBitwardenRef(secretRef: string): Promise<{
    ok: boolean;
    resolved_bytes?: number;
    message?: string;
    error?: string;
  }> {
    return this.request('/api/v1/secrets/bitwarden/test', {
      method: 'POST',
      body: JSON.stringify({ secret_ref: secretRef }),
    });
  }

  async installBitwardenCli(): Promise<import('@/types/protocol').BitwardenStatusResponse> {
    return this.request('/api/v1/secrets/bitwarden/install-cli', {
      method: 'POST',
    });
  }

  async installBwsCli(): Promise<import('@/types/protocol').BitwardenStatusResponse> {
    return this.request('/api/v1/secrets/bitwarden/install-bws', {
      method: 'POST',
    });
  }

  async listBitwardenSmSecrets(): Promise<{
    ok: boolean;
    secrets: Array<{
      id: string;
      key: string;
      project_id?: string | null;
      ref_by_key: string;
      ref_by_id: string;
    }>;
  }> {
    return this.request('/api/v1/secrets/bitwarden/secrets');
  }

  async listBitwardenSmProjects(): Promise<{
    ok: boolean;
    projects: Array<{ id: string; name: string; read: boolean; write: boolean }>;
  }> {
    return this.request('/api/v1/secrets/bitwarden/projects');
  }

  async createBitwardenSmSecret(req: {
    key: string;
    value: string;
    project_id?: string | null;
    note?: string | null;
  }): Promise<{
    ok: boolean;
    secret: {
      id: string;
      key: string;
      project_id?: string | null;
      ref_by_key: string;
      ref_by_id: string;
    };
  }> {
    return this.request('/api/v1/secrets/bitwarden/secrets', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async deleteBitwardenSmSecret(id: string): Promise<{ ok: boolean; deleted_id: string }> {
    return this.request(`/api/v1/secrets/bitwarden/secrets/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  // 1Password (Connect Server HTTP API + Service Account / Desktop CLI)
  async getOnePasswordStatus(): Promise<import('@/types/protocol').OnePasswordStatusResponse> {
    return this.request('/api/v1/secrets/onepassword/status');
  }

  async configureOnePassword(req: {
    mode?: string;
    connect_host?: string;
    default_vault?: string;
    account?: string;
    tls_skip_verify?: boolean;
    token?: string;
  }): Promise<{
    ok: boolean;
    connected: boolean;
    mode: string;
    connect_host: string;
    default_vault: string;
    vault_count: number;
    vaults: import('@/types/protocol').OnePasswordVaultSummary[];
  }> {
    return this.request('/api/v1/secrets/onepassword/configure', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async testOnePassword(secret_ref?: string): Promise<{
    ok: boolean;
    connected?: boolean;
    resolved?: boolean;
    length?: number;
    vault_count?: number;
    detail: string;
  }> {
    return this.request('/api/v1/secrets/onepassword/test', {
      method: 'POST',
      body: JSON.stringify(secret_ref ? { secret_ref } : {}),
    });
  }

  async disconnectOnePassword(): Promise<{ ok: boolean; connected: boolean }> {
    return this.request('/api/v1/secrets/onepassword/disconnect', {
      method: 'POST',
      body: JSON.stringify({}),
    });
  }

  async listOnePasswordVaults(): Promise<{
    ok: boolean;
    vaults: import('@/types/protocol').OnePasswordVaultSummary[];
  }> {
    return this.request('/api/v1/secrets/onepassword/vaults');
  }

  // HashiCorp Vault / OpenBao (Pure-Rust KV v2/v1 HTTP API + CLI fallback)
  async getHashiCorpVaultStatus(): Promise<
    import('@/types/protocol').HashiCorpVaultStatusResponse
  > {
    return this.request('/api/v1/secrets/hashicorp-vault/status');
  }

  async configureHashiCorpVault(req: {
    address?: string;
    namespace?: string;
    kv_mount?: string;
    kv_version?: number;
    path_prefix?: string;
    auth_method?: string;
    approle_mount?: string;
    role_id?: string;
    tls_skip_verify?: boolean;
    token?: string;
    secret_id?: string;
  }): Promise<{
    ok: boolean;
    connected: boolean;
    address: string;
    namespace: string;
    kv_mount: string;
    kv_version: number;
    path_prefix: string;
    auth_method: string;
  }> {
    return this.request('/api/v1/secrets/hashicorp-vault/configure', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async testHashiCorpVault(secret_ref?: string): Promise<{
    ok: boolean;
    connected?: boolean;
    resolved?: boolean;
    length?: number;
    detail: string;
  }> {
    return this.request('/api/v1/secrets/hashicorp-vault/test', {
      method: 'POST',
      body: JSON.stringify(secret_ref ? { secret_ref } : {}),
    });
  }

  async disconnectHashiCorpVault(): Promise<{ ok: boolean; connected: boolean }> {
    return this.request('/api/v1/secrets/hashicorp-vault/disconnect', {
      method: 'POST',
      body: JSON.stringify({}),
    });
  }

  async listHashiCorpVaultSecrets(): Promise<{
    ok: boolean;
    secrets: import('@/types/protocol').HashiCorpVaultSecretEntry[];
  }> {
    return this.request('/api/v1/secrets/hashicorp-vault/secrets');
  }

  async getDefaultSecretVault(): Promise<DefaultSecretVaultResponse> {
    return this.request('/api/v1/secrets/default-vault');
  }

  async setDefaultSecretVault(req: {
    default_secret_vault: string;
    default_vault_target?: string | null;
  }): Promise<DefaultSecretVaultResponse> {
    return this.request('/api/v1/secrets/default-vault', {
      method: 'PUT',
      body: JSON.stringify(req),
    });
  }

  async migrateIntegrationsToVault(req?: {
    target_vault?: string | null;
    target_project_id?: string | null;
    force_resync?: boolean;
    include_project_secrets?: boolean;
  }): Promise<MigrateVaultSecretsResponse> {
    return this.request('/api/v1/secrets/migrate-integrations', {
      method: 'POST',
      body: JSON.stringify(req ?? {}),
    });
  }

  async pushExternalSecret(
    req: import('@/types/protocol').PushExternalSecretRequest
  ): Promise<{ ok: boolean; secret: ProjectSecretSpec; seq: number }> {
    return this.request('/api/v1/secrets/push-external', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  // Per-Infra Rotating Auth & Secret Broker Leases
  async listInfraLeases(
    infraId: string
  ): Promise<import('@/types/protocol').ListInfraLeasesResponse> {
    return this.request(`/api/v1/infras/${encodeURIComponent(infraId)}/leases`);
  }

  async issueInfraLease(
    infraId: string,
    req: import('@/types/protocol').IssueInfraLeaseRequest
  ): Promise<import('@/types/protocol').IssueInfraLeaseResponse> {
    return this.request(`/api/v1/infras/${encodeURIComponent(infraId)}/leases`, {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async revokeInfraLeases(
    infraId: string,
    req?: import('@/types/protocol').RevokeInfraLeaseRequest
  ): Promise<import('@/types/protocol').RevokeInfraLeaseResponse> {
    return this.request(`/api/v1/infras/${encodeURIComponent(infraId)}/leases/revoke`, {
      method: 'POST',
      body: JSON.stringify(req ?? {}),
    });
  }

  async listGlobalInfraLeaseAudit(params?: {
    infra_id?: string;
    limit?: number;
  }): Promise<{ ok: boolean; audit: import('@/types/protocol').InfraLeaseAuditEvent[] }> {
    const qs = new URLSearchParams();
    if (params?.infra_id) qs.set('infra_id', params.infra_id);
    if (params?.limit) qs.set('limit', String(params.limit));
    const suffix = qs.toString() ? `?${qs.toString()}` : '';
    return this.request(`/api/v1/infra-leases/audit${suffix}`);
  }

  // Optional WebSocket Realtime Collaboration status, config, and short-lived WS ticket
  async getCollabStatus(): Promise<import('@/types/protocol').CollabStatusResponse> {
    return this.request('/api/v1/collab/status');
  }

  async mintCollabWsTicket(): Promise<{
    ok: boolean;
    ticket: string;
    expires_in_secs?: number;
    expires_in?: number;
  }> {
    return this.request(
      '/api/v1/collab/ws-ticket',
      {
        method: 'POST',
        body: JSON.stringify({}),
      },
      8_000
    );
  }

  /** Core's single networking policy: ranks routes best-first with the reason for each. */
  async rankNetworkRoutes(urls: string[]): Promise<{
    ok: boolean;
    routes: Array<{
      url: string;
      kind: string;
      mesh?: string | null;
      credential_safe: boolean;
      rank: number;
      label: string;
    }>;
  }> {
    return this.request(
      '/api/v1/network/rank',
      { method: 'POST', body: JSON.stringify({ urls }) },
      6_000
    );
  }

  /** Mesh VPNs Core detects as connected on its machine. */
  async getNetworkStatus(): Promise<{
    ok: boolean;
    meshes: Array<{ product: string; interface: string; address: string; network: string }>;
  }> {
    return this.request('/api/v1/network/status', {}, 6_000);
  }

  async mintPeerCollabWsTicket(req: {
    target_url: string;
    infra_id?: string | null;
  }): Promise<{
    ok: boolean;
    ticket: string;
    expires_in_secs?: number;
    unsupported?: boolean;
    /** Set when Core switched to a secure address for the same hub (e.g. Tailscale over LAN). */
    hub_url?: string | null;
  }> {
    return this.request(
      '/api/v1/collab/peer-ws-ticket',
      {
        method: 'POST',
        body: JSON.stringify({
          target_url: req.target_url,
          ...(req.infra_id ? { infra_id: req.infra_id } : {}),
        }),
      },
      12_000
    );
  }

  async updateCollabConfig(
    req: import('@/types/protocol').UpdateCollabConfigRequest
  ): Promise<{
    ok: boolean;
    config: import('@/types/protocol').CollabConfig;
    scope: import('@/types/protocol').CollabScope;
  }> {
    return this.request('/api/v1/collab/config', {
      method: 'PUT',
      body: JSON.stringify(req),
    });
  }

  async mergeCloudPeerBundle(req: {
    managed_infras: import('@/types/protocol').ManagedInfraSpec[];
    devices: import('@/types/protocol').SyncedDeviceRecord[];
    tombstones?: Record<string, string>;
  }): Promise<{
    ok: boolean;
    merged_infras: number;
    merged_devices: number;
    managed_infras: import('@/types/protocol').ManagedInfraSpec[];
    devices: import('@/types/protocol').SyncedDeviceRecord[];
  }> {
    return this.request(
      '/api/v1/account/merge-cloud-bundle',
      {
        method: 'POST',
        body: JSON.stringify(req),
      },
      10_000
    );
  }

  // ==========================================================================
  // Transferable Agent Capsules & Long-Lived Subagent Pool
  // ==========================================================================

  async createAgentCapsule(
    agentId: string,
    req: import('@/types/protocol').CreateAgentCapsuleRequest = {}
  ): Promise<{
    ok: boolean;
    capsule: import('@/types/protocol').AgentCapsuleSummary;
    compatibility: import('@/types/protocol').CapsuleCompatibilityReport;
  }> {
    return this.request(
      `/api/v1/agents/${encodeURIComponent(agentId)}/capsules`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      },
      60_000
    );
  }

  async listCapsules(params?: {
    project_id?: string;
    source_agent_id?: string;
    pool_id?: string;
    limit?: number;
  }): Promise<{
    ok: boolean;
    capsules: import('@/types/protocol').AgentCapsuleSummary[];
    active_replication_backend: string;
    replication_config: import('@/types/protocol').CapsuleReplicationConfig;
    harness_version: string;
    capsule_schema_version: number;
  }> {
    const qs = new URLSearchParams();
    if (params?.project_id) qs.set('project_id', params.project_id);
    if (params?.source_agent_id) qs.set('source_agent_id', params.source_agent_id);
    if (params?.pool_id) qs.set('pool_id', params.pool_id);
    if (params?.limit) qs.set('limit', String(params.limit));
    const suffix = qs.toString() ? `?${qs.toString()}` : '';
    return this.request(`/api/v1/capsules${suffix}`);
  }

  async deleteCapsule(capsuleId: string): Promise<{ ok: boolean; deleted: boolean }> {
    return this.request(`/api/v1/capsules/${encodeURIComponent(capsuleId)}`, {
      method: 'DELETE',
    });
  }

  async exportCapsuleJson(capsuleId: string): Promise<{
    ok: boolean;
    capsule_id: string;
    filename: string;
    size_bytes: number;
    mdk_agent_base64: string;
  }> {
    return this.request(
      `/api/v1/capsules/${encodeURIComponent(capsuleId)}/export?format=json`,
      undefined,
      60_000
    );
  }

  async importCapsule(
    mdkAgentBase64: string,
    replicate = false
  ): Promise<{
    ok: boolean;
    capsule: import('@/types/protocol').AgentCapsuleSummary;
    compatibility: import('@/types/protocol').CapsuleCompatibilityReport;
  }> {
    return this.request(
      '/api/v1/capsules/import',
      {
        method: 'POST',
        body: JSON.stringify({ mdk_agent_base64: mdkAgentBase64, replicate }),
      },
      90_000
    );
  }

  async restoreCapsule(
    capsuleId: string,
    req: import('@/types/protocol').RestoreAgentCapsuleRequest = {}
  ): Promise<{
    ok: boolean;
    agent: import('@/types/protocol').AgentSessionSpec;
    compatibility: import('@/types/protocol').CapsuleCompatibilityReport;
  }> {
    return this.request(
      `/api/v1/capsules/${encodeURIComponent(capsuleId)}/restore`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      },
      60_000
    );
  }

  async transferAgent(
    agentId: string,
    req: import('@/types/protocol').TransferAgentRequest
  ): Promise<{
    ok: boolean;
    capsule: import('@/types/protocol').AgentCapsuleSummary;
    agent: import('@/types/protocol').AgentSessionSpec;
    compatibility: import('@/types/protocol').CapsuleCompatibilityReport;
    target_infra_id: string;
    paused_source: boolean;
  }> {
    return this.request(
      `/api/v1/agents/${encodeURIComponent(agentId)}/transfer`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      },
      90_000
    );
  }

  async replicateCapsule(capsuleId: string): Promise<{
    ok: boolean;
    capsule: import('@/types/protocol').AgentCapsuleSummary;
    replication: import('@/types/protocol').CapsuleReplicationState;
  }> {
    return this.request(
      `/api/v1/capsules/${encodeURIComponent(capsuleId)}/replicate`,
      { method: 'POST' },
      60_000
    );
  }

  async syncCapsules(): Promise<{
    ok: boolean;
    backend: string;
    pushed: number;
    pulled: number;
    errors: string[];
  }> {
    return this.request('/api/v1/capsules/sync', { method: 'POST' }, 60_000);
  }

  async getCapsuleConfig(): Promise<{
    ok: boolean;
    config: import('@/types/protocol').CapsuleReplicationConfig;
    has_external_token: boolean;
    active_backend: string;
  }> {
    return this.request('/api/v1/capsules/config');
  }

  async updateCapsuleConfig(
    req: import('@/types/protocol').CapsuleReplicationConfig & {
      external_bearer_token?: string;
    }
  ): Promise<{
    ok: boolean;
    config: import('@/types/protocol').CapsuleReplicationConfig;
    active_backend: string;
  }> {
    return this.request('/api/v1/capsules/config', {
      method: 'PUT',
      body: JSON.stringify(req),
    });
  }

  async listSubagentPool(projectId?: string): Promise<{
    ok: boolean;
    members: import('@/types/protocol').SubagentPoolMember[];
  }> {
    const suffix = projectId ? `?project_id=${encodeURIComponent(projectId)}` : '';
    return this.request(`/api/v1/subagent-pool${suffix}`);
  }

  async registerSubagentPool(
    req: import('@/types/protocol').RegisterSubagentPoolRequest
  ): Promise<{
    ok: boolean;
    member: import('@/types/protocol').SubagentPoolMember;
  }> {
    return this.request('/api/v1/subagent-pool', {
      method: 'POST',
      body: JSON.stringify(req),
    });
  }

  async deleteSubagentPool(poolId: string): Promise<{ ok: boolean; deleted: boolean }> {
    return this.request(`/api/v1/subagent-pool/${encodeURIComponent(poolId)}`, {
      method: 'DELETE',
    });
  }

  async dispatchSubagentPool(
    poolId: string,
    req: import('@/types/protocol').DispatchSubagentPoolRequest
  ): Promise<{
    ok: boolean;
    pool_id: string;
    dispatch_id: string;
    agent_id: string;
    reused_warm: boolean;
    wake_mode_used: string;
    cleared_scratch_entries: number;
    member: import('@/types/protocol').SubagentPoolMember;
  }> {
    return this.request(
      `/api/v1/subagent-pool/${encodeURIComponent(poolId)}/dispatch`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      },
      60_000
    );
  }

  async saveSubagentPoolNotes(
    poolId: string,
    req: import('@/types/protocol').SaveSubagentPoolNotesRequest
  ): Promise<{
    ok: boolean;
    member: import('@/types/protocol').SubagentPoolMember;
    capsule_id?: string | null;
    hibernated: boolean;
    cleared_scratch_entries: number;
  }> {
    return this.request(
      `/api/v1/subagent-pool/${encodeURIComponent(poolId)}/notes`,
      {
        method: 'POST',
        body: JSON.stringify(req),
      },
      60_000
    );
  }

  async hibernateSubagentPool(poolId: string): Promise<{
    ok: boolean;
    member: import('@/types/protocol').SubagentPoolMember;
    capsule_id?: string | null;
    hibernated: boolean;
  }> {
    return this.request(
      `/api/v1/subagent-pool/${encodeURIComponent(poolId)}/hibernate`,
      { method: 'POST' },
      60_000
    );
  }

  async clearSubagentPoolScratch(poolId: string): Promise<{
    ok: boolean;
    pool_id: string;
    removed_entries: number;
  }> {
    return this.request(
      `/api/v1/subagent-pool/${encodeURIComponent(poolId)}/clear-scratch`,
      { method: 'POST' }
    );
  }
}

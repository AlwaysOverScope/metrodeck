<script setup lang="ts">
import { computed, reactive, ref, watch } from 'vue';
import { useAppStore } from '@/stores/app';
import type {
  McpAccessPolicy,
  McpServerIntegration,
  McpTransportKind,
  UpsertMcpIntegrationRequest,
} from '@/types/protocol';

interface KvRow {
  key: string;
  value: string;
  isSecret: boolean;
  existingSecret?: boolean;
}

const props = withDefaults(
  defineProps<{
    open: boolean;
    editing?: McpServerIntegration | null;
    defaultAgentId?: string | null;
  }>(),
  {
    editing: null,
    defaultAgentId: null,
  }
);

const emit = defineEmits<{
  (e: 'close'): void;
  (e: 'saved', mcp: McpServerIntegration): void;
}>();

const app = useAppStore();

const mode = ref<'form' | 'json'>('form');
const jsonSnippet = ref('');
const jsonError = ref<string | null>(null);
const saving = ref(false);
const errorMsg = ref<string | null>(null);

const form = reactive({
  id: '' as string,
  name: '',
  server_key: '',
  description: '',
  transport: 'stdio' as McpTransportKind,
  command: '',
  argsText: '',
  url: '',
  access_policy: 'selective_agents' as McpAccessPolicy,
  allowed_agent_ids: [] as string[],
  enabled: true,
});

const envRows = ref<KvRow[]>([]);
const headerRows = ref<KvRow[]>([]);
const removedSecretEnvKeys = ref<string[]>([]);
const removedSecretHeaderKeys = ref<string[]>([]);

const allAgents = computed(() => app.agents);

function resetForm() {
  mode.value = 'form';
  jsonSnippet.value = '';
  jsonError.value = null;
  errorMsg.value = null;
  removedSecretEnvKeys.value = [];
  removedSecretHeaderKeys.value = [];

  const src = props.editing;
  if (src) {
    form.id = src.id;
    form.name = src.name;
    form.server_key = src.server_key;
    form.description = src.description || '';
    form.transport = src.transport;
    form.command = src.command || '';
    form.argsText = (src.args || []).join(' ');
    form.url = src.url || '';
    form.access_policy = src.access_policy;
    form.allowed_agent_ids = [...(src.allowed_agent_ids || [])];
    form.enabled = src.enabled;

    const envs: KvRow[] = [];
    for (const [k, v] of Object.entries(src.env || {})) {
      envs.push({ key: k, value: v, isSecret: false });
    }
    for (const [k, uri] of Object.entries(src.secret_env_refs || {})) {
      envs.push({ key: k, value: uri, isSecret: true });
    }
    for (const k of src.configured_secret_env_keys || []) {
      if (!src.secret_env_refs?.[k]) {
        envs.push({ key: k, value: '', isSecret: true, existingSecret: true });
      }
    }
    envRows.value = envs;

    const hdrs: KvRow[] = [];
    for (const [k, v] of Object.entries(src.headers || {})) {
      hdrs.push({ key: k, value: v, isSecret: false });
    }
    for (const [k, uri] of Object.entries(src.secret_header_refs || {})) {
      hdrs.push({ key: k, value: uri, isSecret: true });
    }
    for (const k of src.configured_secret_header_keys || []) {
      if (!src.secret_header_refs?.[k]) {
        hdrs.push({ key: k, value: '', isSecret: true, existingSecret: true });
      }
    }
    headerRows.value = hdrs;
  } else {
    form.id = '';
    form.name = '';
    form.server_key = '';
    form.description = '';
    form.transport = 'stdio';
    form.command = '';
    form.argsText = '';
    form.url = '';
    form.access_policy = props.defaultAgentId ? 'selective_agents' : 'selective_agents';
    form.allowed_agent_ids = props.defaultAgentId ? [props.defaultAgentId] : [];
    form.enabled = true;
    envRows.value = [];
    headerRows.value = [];
  }
}

watch(
  () => [props.open, props.editing, props.defaultAgentId],
  ([isOpen]) => {
    if (isOpen) resetForm();
  },
  { immediate: true }
);

function parseArgs(raw: string): string[] {
  const out: string[] = [];
  let cur = '';
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else {
        cur += ch;
      }
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (cur.length > 0) {
        out.push(cur);
        cur = '';
      }
    } else {
      cur += ch;
    }
  }
  if (cur.length > 0) out.push(cur);
  return out;
}

function isExternalSecretUri(val: string): boolean {
  const t = val.trim();
  return (
    t.startsWith('bw://') ||
    t.startsWith('bws://') ||
    t.startsWith('op://') ||
    t.startsWith('vault://') ||
    t.startsWith('infisical://') ||
    t.startsWith('env://')
  );
}

function addEnvRow() {
  envRows.value.push({ key: '', value: '', isSecret: false });
}

function removeEnvRow(idx: number) {
  const row = envRows.value[idx];
  if (row?.existingSecret && row.key.trim()) {
    removedSecretEnvKeys.value.push(row.key.trim());
  }
  envRows.value.splice(idx, 1);
}

function addHeaderRow() {
  headerRows.value.push({ key: '', value: '', isSecret: false });
}

function removeHeaderRow(idx: number) {
  const row = headerRows.value[idx];
  if (row?.existingSecret && row.key.trim()) {
    removedSecretHeaderKeys.value.push(row.key.trim());
  }
  headerRows.value.splice(idx, 1);
}

function toggleAllowedAgent(agentId: string) {
  const idx = form.allowed_agent_ids.indexOf(agentId);
  if (idx >= 0) {
    form.allowed_agent_ids.splice(idx, 1);
  } else {
    form.allowed_agent_ids.push(agentId);
  }
}

function parseJsonImport() {
  jsonError.value = null;
  try {
    const parsed = JSON.parse(jsonSnippet.value.trim()) as Record<string, unknown>;
    const serversMap =
      parsed.mcpServers && typeof parsed.mcpServers === 'object'
        ? (parsed.mcpServers as Record<string, Record<string, unknown>>)
        : parsed;

    const entries = Object.entries(serversMap).filter(
      ([, v]) => v && typeof v === 'object' && ('command' in v || 'url' in v || 'serverUrl' in v)
    );
    let serverKey = '';
    let cfg: Record<string, unknown> | null = null;
    if (entries.length > 0) {
      serverKey = entries[0][0];
      cfg = entries[0][1] as Record<string, unknown>;
    } else if ('command' in parsed || 'url' in parsed || 'serverUrl' in parsed) {
      cfg = parsed;
    }

    if (!cfg) {
      jsonError.value = 'Could not find a command or url field in that JSON snippet.';
      return;
    }

    if (serverKey) {
      form.server_key = serverKey;
      if (!form.name.trim()) {
        form.name = serverKey
          .split(/[-_]+/)
          .filter(Boolean)
          .map((w) => w.charAt(0).toUpperCase() + w.slice(1))
          .join(' ');
      }
    }

    const urlVal =
      typeof cfg.url === 'string'
        ? cfg.url
        : typeof cfg.serverUrl === 'string'
          ? cfg.serverUrl
          : '';
    if (urlVal) {
      form.transport = 'http';
      form.url = urlVal;
      headerRows.value = [];
      if (cfg.headers && typeof cfg.headers === 'object') {
        for (const [k, v] of Object.entries(cfg.headers as Record<string, unknown>)) {
          const looksSecret = /auth|token|key|secret|bearer/i.test(k);
          headerRows.value.push({ key: k, value: String(v ?? ''), isSecret: looksSecret });
        }
      }
    } else if (typeof cfg.command === 'string') {
      form.transport = 'stdio';
      form.command = cfg.command;
      form.argsText = Array.isArray(cfg.args) ? cfg.args.map(String).join(' ') : '';
      envRows.value = [];
      if (cfg.env && typeof cfg.env === 'object') {
        for (const [k, v] of Object.entries(cfg.env as Record<string, unknown>)) {
          const looksSecret = /token|key|secret|pass|auth/i.test(k);
          envRows.value.push({ key: k, value: String(v ?? ''), isSecret: looksSecret });
        }
      }
    }
    mode.value = 'form';
  } catch (e) {
    jsonError.value = e instanceof Error ? e.message : 'Invalid JSON';
  }
}

async function submit() {
  errorMsg.value = null;
  if (!form.name.trim()) {
    errorMsg.value = 'Enter a display name for this MCP server.';
    return;
  }
  if (form.transport === 'stdio' && !form.command.trim()) {
    errorMsg.value = 'Enter a command (e.g. npx, uvx, or binary path).';
    return;
  }
  if (form.transport === 'http' && !/^https?:\/\//i.test(form.url.trim())) {
    errorMsg.value = 'Enter a valid http:// or https:// MCP endpoint URL.';
    return;
  }

  const env: Record<string, string> = {};
  const secret_env: Record<string, string> = {};
  const secret_env_refs: Record<string, string> = {};
  for (const row of envRows.value) {
    const k = row.key.trim();
    const v = row.value.trim();
    if (!k) continue;
    if (row.isSecret) {
      if (!v) continue;
      if (isExternalSecretUri(v)) {
        secret_env_refs[k] = v;
      } else {
        secret_env[k] = v;
      }
    } else {
      env[k] = row.value;
    }
  }

  const headers: Record<string, string> = {};
  const secret_headers: Record<string, string> = {};
  const secret_header_refs: Record<string, string> = {};
  for (const row of headerRows.value) {
    const k = row.key.trim();
    const v = row.value.trim();
    if (!k) continue;
    if (row.isSecret) {
      if (!v) continue;
      if (isExternalSecretUri(v)) {
        secret_header_refs[k] = v;
      } else {
        secret_headers[k] = v;
      }
    } else {
      headers[k] = row.value;
    }
  }

  const payload: UpsertMcpIntegrationRequest = {
    id: form.id || undefined,
    name: form.name.trim(),
    server_key: form.server_key.trim() || undefined,
    description: form.description.trim(),
    transport: form.transport,
    command: form.transport === 'stdio' ? form.command.trim() : null,
    args: form.transport === 'stdio' ? parseArgs(form.argsText) : [],
    url: form.transport === 'http' ? form.url.trim() : null,
    env,
    headers,
    secret_env,
    secret_headers,
    secret_env_refs,
    secret_header_refs,
    remove_secret_env_keys: removedSecretEnvKeys.value,
    remove_secret_header_keys: removedSecretHeaderKeys.value,
    access_policy: form.access_policy,
    allowed_agent_ids: form.access_policy === 'selective_agents' ? form.allowed_agent_ids : [],
    enabled: form.enabled,
  };

  saving.value = true;
  try {
    const saved = await app.upsertMcpIntegration(payload);
    emit('saved', saved);
    emit('close');
  } catch (e) {
    errorMsg.value = e instanceof Error ? e.message : 'Failed to save MCP server.';
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <Teleport to="body">
    <div v-if="open" class="ae-scrim" @click.self="emit('close')">
      <div class="ae-modal mcp-editor-modal" role="dialog" aria-modal="true" aria-label="Configure MCP Server">
        <div class="ae-section-header">
          <div>
            <h2 style="margin: 0; font-size: 16px; font-weight: 650">
              {{ editing ? `Edit MCP · ${editing.name}` : 'Add MCP Server' }}
            </h2>
            <div class="muted" style="font-size: 12px; margin-top: 2px">
              Connect an external stdio or Streamable HTTP MCP server with host-vaulted secrets
            </div>
          </div>
          <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="emit('close')">
            Close
          </button>
        </div>

        <div class="mcp-mode-tabs" role="tablist">
          <button
            type="button"
            class="mcp-mode-tab"
            :class="{ 'mcp-mode-tab--active': mode === 'form' }"
            @click="mode = 'form'"
          >
            Configure
          </button>
          <button
            type="button"
            class="mcp-mode-tab"
            :class="{ 'mcp-mode-tab--active': mode === 'json' }"
            @click="mode = 'json'"
          >
            Paste JSON
          </button>
        </div>

        <!-- JSON Quick Import -->
        <div v-if="mode === 'json'" class="mcp-json-pane">
          <div class="muted" style="font-size: 12px">
            Paste a standard <code class="mono">mcpServers</code> JSON block (Claude Desktop, Cursor, or docs format):
          </div>
          <textarea
            v-model="jsonSnippet"
            class="ae-input mono mcp-json-textarea"
            rows="9"
            placeholder='{
  "mcpServers": {
    "playwright": {
      "command": "npx",
      "args": ["-y", "@playwright/mcp@latest"]
    }
  }
}'
          />
          <div v-if="jsonError" class="mcp-err">{{ jsonError }}</div>
          <div class="mcp-footer-actions">
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="mode = 'form'">
              Back
            </button>
            <button
              type="button"
              class="ae-btn ae-btn--primary ae-btn--sm"
              :disabled="!jsonSnippet.trim()"
              @click="parseJsonImport"
            >
              Parse JSON into Form
            </button>
          </div>
        </div>

        <!-- Guided Form -->
        <form v-else class="mcp-form" @submit.prevent="submit">
          <div class="mcp-grid-2">
            <label class="mcp-field">
              <span class="mcp-label">Name</span>
              <input
                v-model="form.name"
                class="ae-input"
                type="text"
                placeholder="e.g. Playwright, Context7, Linear"
                required
              />
            </label>
            <label class="mcp-field">
              <span class="mcp-label">Server Key <span class="muted">(optional)</span></span>
              <input
                v-model="form.server_key"
                class="ae-input mono"
                type="text"
                placeholder="auto-generated from name"
              />
            </label>
          </div>

          <label class="mcp-field">
            <span class="mcp-label">Description <span class="muted">(shown to agents via list_mcps)</span></span>
            <input
              v-model="form.description"
              class="ae-input"
              type="text"
              placeholder="e.g. Headless browser automation & UI inspection"
            />
          </label>

          <!-- Transport Selector -->
          <div class="mcp-field">
            <span class="mcp-label">Transport</span>
            <div class="mcp-seg-group" role="radiogroup" aria-label="MCP Transport">
              <button
                type="button"
                class="mcp-seg-btn"
                :class="{ 'mcp-seg-btn--active': form.transport === 'stdio' }"
                @click="form.transport = 'stdio'"
              >
                Stdio (Command)
              </button>
              <button
                type="button"
                class="mcp-seg-btn"
                :class="{ 'mcp-seg-btn--active': form.transport === 'http' }"
                @click="form.transport = 'http'"
              >
                HTTP (Streamable URL)
              </button>
            </div>
          </div>

          <!-- Stdio Config -->
          <template v-if="form.transport === 'stdio'">
            <div class="mcp-grid-2">
              <label class="mcp-field">
                <span class="mcp-label">Command</span>
                <input
                  v-model="form.command"
                  class="ae-input mono"
                  type="text"
                  placeholder="npx, uvx, or /path/to/bin"
                />
              </label>
              <label class="mcp-field">
                <span class="mcp-label">Arguments</span>
                <input
                  v-model="form.argsText"
                  class="ae-input mono"
                  type="text"
                  placeholder="-y @playwright/mcp@latest"
                />
              </label>
            </div>

            <div class="mcp-field">
              <div class="mcp-kv-head">
                <span class="mcp-label">Environment Variables</span>
                <button type="button" class="ae-btn ae-btn--ghost ae-btn--xs" @click="addEnvRow">
                  + Add Env
                </button>
              </div>
              <div v-if="envRows.length === 0" class="muted" style="font-size: 11px">
                Optional. Mark tokens as Secret to store in Host Vault or pass a <code class="mono">bw://</code> / <code class="mono">op://</code> / <code class="mono">env://</code> ref.
              </div>
              <div v-for="(row, idx) in envRows" :key="idx" class="mcp-kv-row">
                <input
                  v-model="row.key"
                  class="ae-input mono mcp-kv-key"
                  type="text"
                  placeholder="KEY"
                />
                <input
                  v-model="row.value"
                  class="ae-input mono mcp-kv-val"
                  :type="row.isSecret && !isExternalSecretUri(row.value) ? 'password' : 'text'"
                  :placeholder="row.existingSecret ? 'Saved in Vault (leave blank to keep)' : row.isSecret ? 'secret value or bw://...' : 'value'"
                />
                <label class="mcp-secret-chk" title="Store in Host Vault instead of SQLite">
                  <input v-model="row.isSecret" type="checkbox" />
                  <span>Secret</span>
                </label>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  aria-label="Remove env row"
                  @click="removeEnvRow(idx)"
                >
                  ×
                </button>
              </div>
            </div>
          </template>

          <!-- HTTP Config -->
          <template v-else>
            <label class="mcp-field">
              <span class="mcp-label">Endpoint URL</span>
              <input
                v-model="form.url"
                class="ae-input mono"
                type="url"
                placeholder="https://mcp.example.com/mcp"
              />
            </label>

            <div class="mcp-field">
              <div class="mcp-kv-head">
                <span class="mcp-label">HTTP Headers</span>
                <button type="button" class="ae-btn ae-btn--ghost ae-btn--xs" @click="addHeaderRow">
                  + Add Header
                </button>
              </div>
              <div v-if="headerRows.length === 0" class="muted" style="font-size: 11px">
                Optional. Mark Authorization headers as Secret to keep them in Host Vault or bind via <code class="mono">bw://</code> / <code class="mono">op://</code>.
              </div>
              <div v-for="(row, idx) in headerRows" :key="idx" class="mcp-kv-row">
                <input
                  v-model="row.key"
                  class="ae-input mono mcp-kv-key"
                  type="text"
                  placeholder="Authorization"
                />
                <input
                  v-model="row.value"
                  class="ae-input mono mcp-kv-val"
                  :type="row.isSecret && !isExternalSecretUri(row.value) ? 'password' : 'text'"
                  :placeholder="row.existingSecret ? 'Saved in Vault (leave blank to keep)' : row.isSecret ? 'Bearer ... or bw://...' : 'value'"
                />
                <label class="mcp-secret-chk" title="Store in Host Vault instead of SQLite">
                  <input v-model="row.isSecret" type="checkbox" />
                  <span>Secret</span>
                </label>
                <button
                  type="button"
                  class="ae-btn ae-btn--ghost ae-btn--xs"
                  aria-label="Remove header row"
                  @click="removeHeaderRow(idx)"
                >
                  ×
                </button>
              </div>
            </div>
          </template>

          <!-- Agent Access Policy -->
          <div class="mcp-field">
            <span class="mcp-label">Agent Access Policy</span>
            <div class="mcp-seg-group" role="radiogroup" aria-label="Agent Access Policy">
              <button
                type="button"
                class="mcp-seg-btn"
                :class="{ 'mcp-seg-btn--active': form.access_policy === 'all_agents' }"
                @click="form.access_policy = 'all_agents'"
              >
                All Agents
              </button>
              <button
                type="button"
                class="mcp-seg-btn"
                :class="{ 'mcp-seg-btn--active': form.access_policy === 'selective_agents' }"
                @click="form.access_policy = 'selective_agents'"
              >
                Selected Agents
              </button>
              <button
                type="button"
                class="mcp-seg-btn"
                :class="{ 'mcp-seg-btn--active': form.access_policy === 'no_agents' }"
                @click="form.access_policy = 'no_agents'"
              >
                No Agents
              </button>
            </div>
            <div class="muted" style="font-size: 11px; margin-top: 2px">
              {{
                form.access_policy === 'all_agents'
                  ? 'Every agent session automatically gets access to this MCP server.'
                  : form.access_policy === 'selective_agents'
                    ? 'Only chosen sessions (or agents whose Inbox request you approve) get access.'
                    : 'Saved in Integrations, blocked from all agents unless you approve a request or switch policy.'
              }}
            </div>
          </div>

          <!-- Selective Agents Picker -->
          <div v-if="form.access_policy === 'selective_agents'" class="mcp-field">
            <span class="mcp-label">Allowed Sessions ({{ form.allowed_agent_ids.length }})</span>
            <div v-if="allAgents.length === 0" class="muted" style="font-size: 11px">
              No active sessions yet. You can attach this MCP when spawning a session or from the Sessions tab.
            </div>
            <div v-else class="mcp-agent-chips">
              <button
                v-for="ag in allAgents"
                :key="ag.entity_id"
                type="button"
                class="mcp-agent-chip"
                :class="{ 'mcp-agent-chip--on': form.allowed_agent_ids.includes(ag.entity_id) }"
                @click="toggleAllowedAgent(ag.entity_id)"
              >
                <span class="mcp-agent-chip__name">{{ ag.name || ag.entity_id }}</span>
                <span class="mcp-agent-chip__rt mono">{{ typeof ag.runtime === 'string' ? ag.runtime : ag.runtime.custom }}</span>
              </button>
            </div>
          </div>

          <div v-if="errorMsg" class="mcp-err">{{ errorMsg }}</div>

          <div class="mcp-footer-actions">
            <button type="button" class="ae-btn ae-btn--ghost ae-btn--sm" @click="emit('close')">
              Cancel
            </button>
            <button type="submit" class="ae-btn ae-btn--primary ae-btn--sm" :disabled="saving">
              {{ saving ? 'Saving…' : editing ? 'Save Changes' : 'Add MCP Server' }}
            </button>
          </div>
        </form>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.mcp-editor-modal {
  width: min(580px, calc(100vw - 28px));
  max-height: calc(100vh - 48px);
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 14px;
}

.mcp-mode-tabs {
  display: inline-flex;
  gap: 4px;
  padding: 3px;
  border-radius: 9px;
  background: var(--ae-bg-elevated, rgba(255, 255, 255, 0.04));
  border: 1px solid var(--ae-border-subtle);
  align-self: flex-start;
}

.mcp-mode-tab {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 12px;
  font-weight: 550;
  padding: 5px 12px;
  border-radius: 6px;
  cursor: pointer;
}

.mcp-mode-tab--active {
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  box-shadow: 0 1px 2px rgba(0, 0, 0, 0.25);
}

.mcp-form,
.mcp-json-pane {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.mcp-grid-2 {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px;
}

@media (max-width: 560px) {
  .mcp-grid-2 {
    grid-template-columns: 1fr;
  }
}

.mcp-field {
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.mcp-label {
  font-size: 12px;
  font-weight: 600;
  color: var(--ae-text-secondary);
}

.mcp-seg-group {
  display: grid;
  grid-auto-flow: column;
  grid-auto-columns: 1fr;
  gap: 4px;
  padding: 3px;
  border-radius: 9px;
  background: var(--ae-bg-elevated, rgba(255, 255, 255, 0.04));
  border: 1px solid var(--ae-border-subtle);
}

.mcp-seg-btn {
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 12px;
  font-weight: 550;
  padding: 6px 10px;
  border-radius: 6px;
  cursor: pointer;
  transition: background 0.14s, color 0.14s;
}

.mcp-seg-btn--active {
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.18));
  color: var(--ae-text-primary);
}

.mcp-kv-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
}

.mcp-kv-row {
  display: flex;
  align-items: center;
  gap: 6px;
}

.mcp-kv-key {
  flex: 0 0 34%;
}

.mcp-kv-val {
  flex: 1 1 auto;
}

.mcp-secret-chk {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  font-size: 11px;
  color: var(--ae-text-muted);
  white-space: nowrap;
  cursor: pointer;
}

.mcp-agent-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 6px;
  max-height: 140px;
  overflow-y: auto;
  padding: 4px 0;
}

.mcp-agent-chip {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 5px 10px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated, rgba(255, 255, 255, 0.03));
  color: var(--ae-text-secondary);
  font-size: 12px;
  cursor: pointer;
}

.mcp-agent-chip--on {
  border-color: var(--ae-accent, #6366f1);
  background: var(--ae-accent-soft, rgba(99, 102, 241, 0.16));
  color: var(--ae-text-primary);
}

.mcp-agent-chip__rt {
  font-size: 10px;
  opacity: 0.7;
}

.mcp-json-textarea {
  font-size: 12px;
  resize: vertical;
  min-height: 150px;
}

.mcp-err {
  font-size: 12px;
  color: var(--ae-danger, #ef4444);
  background: rgba(239, 68, 68, 0.1);
  border: 1px solid rgba(239, 68, 68, 0.25);
  border-radius: 8px;
  padding: 8px 10px;
}

.mcp-footer-actions {
  display: flex;
  justify-content: flex-end;
  gap: 8px;
  margin-top: 4px;
}
</style>

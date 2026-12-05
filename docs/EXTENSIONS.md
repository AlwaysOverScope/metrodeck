# Building MetroDeck Extensions & Tools

MetroDeck lets you extend your AI agent fleet with custom scripts, HTTP webhooks, MCP servers, and host-side Rust services **without forking the core daemon**.

This guide covers the full **Extensions v2** platform (manifests, runtimes, secrets, permissions, 2-phase human approvals, versioning, compatibility contracts, and testing). For writing standalone Rust tool daemons with `mdt-sdk` and registering raw manifests via `mdt`, see [TOOLS.md](./TOOLS.md).

---

## 1. Choosing the Right Integration Path

| Approach | Best For | Where It Runs | Discovery & Permissions |
| :--- | :--- | :--- | :--- |
| **Extension: `script`** | Shell, Python, Node, or compiled CLI scripts | Daemon host or pinned Managed Infra | JSON over `stdin`/`stdout`; Vault secrets via env |
| **Extension: `http`** | Internal webhooks, homelab APIs, n8n/billing services | Remote/local HTTP endpoint | `POST <endpoint>/invoke`; `required_domains` enforced |
| **Extension: `mcp_stdio`** | Local MCP servers (`npx`, Python, Rust binaries) | Spawned on daemon host | Automatic `tools/list` discovery on install/refresh |
| **Extension: `mcp_http`** | Remote Streamable HTTP / SSE MCP servers | Remote HTTP MCP server | Automatic `tools/list` discovery + bearer token |
| **Standalone `mdt-sdk` Service** | Stateful Rust daemons with their own SQLite DB (e.g. `mdt-invoice`, `mdt-stt`) | Dedicated local/homelab port | Registered via `POST /api/v1/tools` or `mdt register` |

> **Security default:** Every custom extension starts in `ask_approval` (or `off`) and every tool starts **deny-by-default** (`PolicyEffect::Deny`). Agents inside `lock-ai` sandboxes never receive raw credentials; secrets are injected strictly on the trusted host at execution time.

---

## 2. Built-In Core Extensions Catalog

MetroDeck ships with built-in MetroDeck `core.*` extensions (managed in **Settings → Tools & Policy**):

| Extension ID | Version | Auto-Seeded | Purpose |
| :--- | :---: | :---: | :--- |
| `core.git` | `1.0.0` | Yes | Local `.bare` worktrees, clone/fetch/pull/push with isolated credentials |
| `core.github` | `1.0.0` | Yes | GitHub repository discovery, repo creation, PR review workflows |
| `core.gitlab` | `1.0.0` | Yes | GitLab repository discovery, repo creation, merge requests |
| `core.browser` | `1.0.0` | Yes | Built-in sandboxed Desktop Browser Preview tabs (`browser_open/reload/close/list`) |
| `core.stt` | `1.1.0` | Yes | Push-to-talk / toggle mic input and speech-to-text (`whisper_cli`, `openai_compat`) |
| `core.agent_rules` | `1.0.0` | Yes | Fleet-wide global rules + attached `.md` knowledge base synced to `CLAUDE.md`, `GEMINI.md`, `AGENTS.md`, and MCP (`agent_rules_*`) |
| `core.invoicing` | `1.0.0` | Catalog | 2-phase human-approved invoicing (`invoice.create_draft` → Inbox Approve → `invoice.send`) |
| `core.wol` | `1.0.0` | Catalog | Wake-on-LAN UDP magic packet sender routable to any LAN Infra node |

---

## 3. Extension Manifest Reference (`metrodeck-extension.json`)

Every extension is represented by an `ExtensionPackage` (see [`crates/metrodeck-protocol/src/extensions.rs`](../crates/metrodeck-protocol/src/extensions.rs)). A real-world reference manifest lives in [`custom-tools/android-deploy/metrodeck-extension.json`](../custom-tools/android-deploy/metrodeck-extension.json).

```json
{
  "id": "ext.my_deploy_helper",
  "name": "My Deploy Helper",
  "version": "1.0.0",
  "description": "Triggers staging deployments and checks release status.",
  "kind": "custom",
  "runtime": "script",
  "extends_core": ["core.github"],
  "endpoint": "/usr/local/bin/my-deploy-helper.py",
  "args": ["--strict"],
  "target_infra_id": null,
  "enabled": true,
  "permission_mode": "ask_approval",
  "scope": "all_projects",
  "project_ids": [],
  "config_schema": [
    {
      "key": "environment",
      "label": "Default Environment",
      "field_type": "select",
      "required": true,
      "description": "Target deployment environment.",
      "default_value": "staging",
      "options": ["staging", "production"]
    },
    {
      "key": "timeout_secs",
      "label": "Script Timeout (Seconds)",
      "field_type": "number",
      "required": false,
      "description": "Clamped between 5 and 600 seconds (default 20).",
      "default_value": 60
    }
  ],
  "config_values": {
    "environment": "staging",
    "timeout_secs": 60
  },
  "secret_fields": [
    {
      "key": "DEPLOY_TOKEN",
      "label": "Deployment API Token",
      "required": true,
      "description": "Stored exclusively in local host Vault (never exported to portable/ sync)."
    }
  ],
  "actions": [
    {
      "name": "deploy.status",
      "description": "Check current deployment status for a service.",
      "args_hint": "{\"service\": \"api\"}",
      "default_effect": "allow",
      "expose_to_lockai": true
    },
    {
      "name": "deploy.trigger",
      "description": "Deploy a release tag to the target environment.",
      "args_hint": "{\"service\": \"api\", \"tag\": \"v1.2.3\"}",
      "default_effect": "require_approval",
      "expose_to_lockai": true
    }
  ],
  "required_domains": ["deploy.internal.example"],
  "compatibility": {
    "min_daemon_version": "0.2.0",
    "protocol_version": 1,
    "uses_apis": [
      "daemon.protocol.v1",
      "runtime.script.json_stdin.v1",
      "api.vault.extensions.v1"
    ]
  },
  "tags": ["deploy", "ops"]
}
```

### Key Field Rules
- **`id`**: Must be 1–80 ASCII characters starting with a letter or digit (`[A-Za-z0-9._-]`), with no `..` or path separators.
- **`permission_mode`**:
  - `"off"` — All actions evaluate to `Deny`.
  - `"ask_approval"` — Agents queue an Approval card in your Desktop/Android Inbox before execution.
  - `"auto_allow"` — Actions run automatically (individual actions can still override with `default_effect: "require_approval"` or `"deny"`).
- **`scope` & `project_ids`**: Choose `"all_projects"` or restrict execution strictly to `"selected_projects"`.
- **`target_infra_id`**: Optional Managed Infra ID (e.g., your homelab node) to route execution remotely via `/infra/v1/extensions/{id}/invoke`.

---

## 4. Runtime Execution Contracts

### A. Script / CLI Runtime (`"runtime": "script"`)

MetroDeck spawns `endpoint` with `args` directly (no shell interpolation), writes a single JSON payload to **`stdin`**, and reads JSON from **`stdout`**.

**Stdin JSON payload:**
```json
{
  "extension_id": "ext.my_deploy_helper",
  "action": "deploy.trigger",
  "args": { "service": "api", "tag": "v1.2.3" },
  "config": { "environment": "staging", "timeout_secs": 60 },
  "project_id": "prj_01abc...",
  "extends_core": ["core.github"],
  "core_context": {
    "core.github": {
      "accounts": [{ "id": "int_gh1", "label": "Personal GitHub", "hostname": "github.com", "is_default": true }],
      "config": {}
    }
  }
}
```

**Environment variables injected into the child process:**
- `METRODECK_EXTENSION_ID` — Extension ID
- `METRODECK_TOOL` — Invoked action name (e.g. `deploy.trigger`)
- `METRODECK_API_URL` — Local daemon base URL (e.g. `http://127.0.0.1:8420`)
- `METRODECK_CORE_EXTS` — Comma-separated `extends_core` list
- `METRODECK_CORE_CONTEXT` — Serialized `core_context` JSON
- `<SECRET_KEY>` and `METRODECK_SECRET_<SECRET_KEY>` — **Only** this extension's host-side Vault secrets

**Expected stdout JSON:**
```json
{
  "result": {
    "ok": true,
    "deployment_id": "dep_987",
    "status": "queued"
  }
}
```
*(If `stdout` is plain JSON without a top-level `"result"` wrapper, the entire object is returned; if non-JSON, `{ "stdout": "<trimmed>" }` is returned. Exit non-zero and write an error message to `stderr` to fail the invocation.)*

**Minimal Python Script Example:**
```python
#!/usr/bin/env python3
import json, os, sys

req = json.load(sys.stdin)
action = req.get("action")
args = req.get("args") or {}
token = os.environ.get("METRODECK_SECRET_DEPLOY_TOKEN", "")

if action == "deploy.status":
    service = args.get("service", "api")
    print(json.dumps({"result": {"service": service, "status": "healthy", "has_token": bool(token)}}))
else:
    print(f"unknown action: {action}", file=sys.stderr)
    sys.exit(1)
```

---

### B. HTTP / Webhook Runtime (`"runtime": "http"`)

MetroDeck sends an HTTP `POST` to `<endpoint>/invoke` (or `<endpoint>` directly if the URL already ends with `/invoke` or contains `/hooks/` or `/webhook`):

- **Headers:** `Content-Type: application/json`, plus `Authorization: Bearer <secret>` if the Vault contains `API_KEY`, `AUTH_TOKEN`, `BEARER_TOKEN`, or another configured secret.
- **Body:** `{ "extension_id", "tool", "action", "args", "config", "project_id", "core_context" }`.
- **Security:**
  - HTTP redirects are disabled (`redirect::Policy::none()`) to prevent cross-origin bearer token leakage.
  - Cloud metadata and link-local IPs (`169.254.0.0/16`, `fe80::/10`, `0.0.0.0`) are blocked.
  - When `required_domains` is non-empty, the target host **must** match an entry in `required_domains` (exact match or subdomain).

---

### C. MCP Server Runtimes (`"mcp_stdio"` and `"mcp_http"`)

MetroDeck acts as a native MCP JSON-RPC 2.0 client:
- **`mcp_stdio`**: Spawns `endpoint` + `args`, injects Vault secrets into the subprocess environment, runs `initialize` → `notifications/initialized` → `tools/list` (for discovery) or `tools/call` (for execution).
- **`mcp_http`**: Posts JSON-RPC 2.0 frames to `endpoint` with `Accept: application/json, text/event-stream` and optional `MCP_AUTH_TOKEN` / `API_KEY` / `AUTH_TOKEN` bearer auth (subject to `required_domains` and SSRF checks).

Discovered MCP tools are automatically namespaced as `<ext_prefix>.<mcp_tool_name>` and synced into the policy engine. Click **Refresh / Discover** (or `POST /api/v1/extensions/{id}/discover`) anytime your MCP server adds tools.

---

### D. 2-Phase Human Approval Workflows (`review_workflow`)

For high-impact actions (sending money/invoices, production deploys, destructive ops), split execution into two actions:

1. **Draft action** (`expose_to_lockai: true`): Prepares the action, returns `{ "summary": "...", "follow_up_args": { ... } }`, and declares:
   ```json
   "review_workflow": {
     "follow_up_tool": "deploy.execute",
     "review_title": "Approve Production Deploy",
     "notify_priority": "high"
   }
   ```
2. **Commit action** (`expose_to_lockai: false`, `default_effect: "deny"`): Only runnable by MetroDeck's trusted host continuation after you tap **Approve** in Desktop or Android Inbox. The continuation automatically attaches `metadata.approved_by`.

---

## 5. Secrets & Storage Boundary

MetroDeck enforces a strict split between portable config and secrets:

- **Portable (SQLite + encrypted sync):** Manifest metadata, `config_values`, `permission_mode`, `scope`, `secret_fields` descriptors (with boolean `is_set` only).
- **Local Host Vault (`data/vault/extensions/<id>/secrets.json`):** Plain secret values written with `0o600` permissions on Unix and **never** returned by any REST endpoint or included in sync bundles.

When updating an extension via `PATCH /api/v1/extensions/{id}`, send `"secrets": { "KEY": "value" }` to set/rotate a secret, or `"secrets": { "KEY": "" }` to delete it.

---

## 6. Versioning, Compatibility & Upgrades

- **SemVer Versioning:** Every extension declares `"version": "MAJOR.MINOR.PATCH"`. Core catalog updates automatically surface an **Update → vX.Y.Z** button in **Settings → Tools & Policy** and **Settings → Updates**.
- **Daemon Compatibility Contract:** Declare `compatibility.min_daemon_version`, `protocol_version`, and `uses_apis` (see [`daemon_supported_apis()`](../crates/metrodeck-server/src/compat.rs) for the canonical capability list). If a daemon update ever breaks an API your extension relies on, MetroDeck safely auto-disables the incompatible extension until a compatible version is installed.
- **Upgrade Endpoints:**
  - `POST /api/v1/extensions/{id}/upgrade` — Upgrades a single extension from the Core Catalog or its `source_url`, preserving your `enabled`, `permission_mode`, `scope`, `config_values`, and Vault secrets.
  - `POST /api/v1/extensions/upgrade-all` — Upgrades all outdated extensions in one shot.

> **Trust & Security Rule:** Installing from a Git repository, local manifest path, or remote `manifest_url` always shows a **Manifest & Security Preview** (`POST /api/v1/extensions/preview`) first. Any extension declaring a local host command (`script` or `mcp_stdio`) requires explicit operator trust confirmation (`trust_local_exec: true`), and all imported extensions start safely in `permission_mode: "ask_approval"`.

---

## 7. Publishing & Installing from a Separate Git Repository

Anyone can build and publish a standalone MetroDeck extension in their own Git repository—no monorepo changes required.

### Recommended Repo Layout
```text
my-metrodeck-extension/
├── metrodeck-extension.json   # ExtensionPackage manifest (use relative paths!)
├── scripts/
│   └── run.py                 # Referenced as "./scripts/run.py" or "python3" + args: ["./scripts/run.py"]
└── README.md
```

Use **relative paths** inside `metrodeck-extension.json` (e.g., `"endpoint": "./scripts/run.sh"` or `"endpoint": "python3", "args": ["./scripts/run.py"]`). When MetroDeck clones your repo into `data/extensions/<id>/`, it automatically resolves relative paths strictly inside that cloned directory and sets the executable bit on Unix.

### 1-Click Install in MetroDeck
1. Open **Settings → Tools & Policy → `+ Custom Extension` → `Git Repo / Manifest`**.
2. Paste your repo URL (e.g. `https://github.com/your-org/my-metrodeck-extension`) — or a local folder/manifest path while developing — and click **Inspect Manifest**.
3. Review the runtime, command, actions, Vault secrets, and compatibility status, check the trust confirmation box if it runs locally, and click **Trust & Install**.
4. Whenever you push a new version and bump `"version"` in `metrodeck-extension.json`, operators can click **Update** (`POST /api/v1/extensions/{id}/upgrade`) to run `git pull --ff-only` and refresh the manifest while keeping their Vault secrets and settings intact.

---

## 8. Installing, Testing & Calling Extensions

### Install via UI
Open **Settings → Tools & Policy → Extensions**:
- Click **Install** on any **Core Catalog** item, or
- Click **+ Custom Extension** to install from a **Git Repo / Manifest**, **MCP Server**, or **Script / Webhook**.

### Preview, Install & Test via REST API
```bash
# Preview a Git repo extension without executing anything
curl -X POST http://127.0.0.1:8420/api/v1/extensions/preview \
  -H "Content-Type: application/json" \
  -d '{"git_repo_url": "https://github.com/your-org/my-metrodeck-extension"}'

# Install after reviewing & trusting the manifest
curl -X POST http://127.0.0.1:8420/api/v1/extensions \
  -H "Content-Type: application/json" \
  -d '{"git_repo_url": "https://github.com/your-org/my-metrodeck-extension", "trust_local_exec": true}'

# Run a live operator test directly from the host
curl -X POST http://127.0.0.1:8420/api/v1/extensions/ext.android_deploy/test \
  -H "Content-Type: application/json" \
  -d '{"action_name": "android.list_devices", "args": {}, "direct_operator_test": true}'
```

### How Agents Call Extensions via MCP
Every Claude Code, Antigravity, and Codex session launched by MetroDeck automatically receives the `metrodeck` MCP server with:
- `search_extensions` — Discover installed and catalog extensions
- `invoke_extension` — Call any enabled extension action (subject to policy & approval gates)
- `request_extension` — Submit an Inbox approval card asking the operator to install a needed extension
- Dedicated first-class MCP shortcuts for `browser_*` (`core.browser`) and `agent_rules_*` (`core.agent_rules`)

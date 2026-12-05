# Custom Tool & Extension Making Guide

You do **not** need to fork MetroDeck or place your code inside this monorepo to build custom tools and extensions. You can create a **brand-new Git repository** (on GitHub, GitLab, or locally), add a `metrodeck-extension.json` manifest, and install it straight into MetroDeck using **Settings → Tools & Policy → `+ Custom Extension`**.

---

## 1. Create Your Extension in a New Repository (Recommended)

Create a standalone repo in your browser (GitHub / GitLab) or locally with this layout:

```text
my-metrodeck-extension/
├── metrodeck-extension.json   # Extension manifest (uses relative script paths)
├── scripts/
│   └── run.py                 # Your script, CLI, or MCP server
└── README.md
```

### Minimal `metrodeck-extension.json`
```json
{
  "id": "ext.my_custom_tool",
  "name": "My Custom Tool",
  "version": "1.0.0",
  "description": "Runs my custom workflow and returns structured JSON.",
  "kind": "custom",
  "runtime": "script",
  "endpoint": "python3",
  "args": ["./scripts/run.py"],
  "permission_mode": "ask_approval",
  "actions": [
    {
      "name": "my_tool.run",
      "description": "Execute the custom task.",
      "args_hint": "{\"target\": \"staging\"}"
    }
  ],
  "secret_fields": [
    {
      "key": "MY_API_KEY",
      "label": "API Key",
      "required": false,
      "description": "Stored strictly in the local host Vault (injected as METRODECK_SECRET_MY_API_KEY)."
    }
  ],
  "compatibility": {
    "min_daemon_version": "0.2.0",
    "protocol_version": 1,
    "uses_apis": ["daemon.protocol.v1", "runtime.script.json_stdin.v1", "api.vault.extensions.v1"]
  }
}
```

### Install It in MetroDeck (1-Click)
1. Open MetroDeck → **Settings → Tools & Policy → `+ Custom Extension` → `Git Repo / Manifest`**.
2. Paste your repo URL (e.g. `https://github.com/you/my-metrodeck-extension`) — or a local folder path while developing — and click **Inspect Manifest**.
3. Review the detected runtime, command, actions, Vault secrets, and compatibility status, confirm trust if it executes a local command, and click **Trust & Install**.
4. MetroDeck clones the repo into `data/extensions/<id>/`, resolves relative paths like `./scripts/run.py` automatically, and supports 1-click **Update** (`git pull --ff-only`) whenever you bump `"version"`.

---

## 2. Example Manifests & Templates in This Repo

Use these working examples as starting points for your own repository:

| Example File | Format | What It Demonstrates |
| :--- | :---: | :--- |
| [`example-custom-tool.json`](./example-custom-tool.json) | Low-level tool manifest (`mdt`) | Two tools: an `exec` Wake-on-LAN script and an `http` CRM email bridge with **2-phase phone approval** (`review_workflow`). |
| [`android-deploy/metrodeck-extension.json`](./android-deploy/metrodeck-extension.json) | Extensions v2 manifest | Complete multi-action `script` extension with `config_schema`, `compatibility.uses_apis`, and timeout config. |
| [`android-deploy/android-deploy.py`](./android-deploy/android-deploy.py) | Script implementation | Reference Python script reading MetroDeck's JSON `stdin` payload and returning `{ "result": ... }` on `stdout`. |
| [`android-deploy/README.md`](./android-deploy/README.md) | Extension README | Example end-user README for a standalone extension. |
| [`configs/tools/invoice-tool.example.json`](../configs/tools/invoice-tool.example.json) | 2-phase HTTP tool | Host-side invoicing draft → phone approve → send contract. |
| [`configs/tools/stt-tool.example.json`](../configs/tools/stt-tool.example.json) | STT HTTP tool | Speech-to-text provider contract. |

---

## 3. Alternative: Registering Raw Tool Manifests via `mdt` CLI

If you prefer standalone low-level tool manifests (like [`example-custom-tool.json`](./example-custom-tool.json)) or custom Rust services built with `mdt-sdk`:

```bash
# Validate manifests without contacting the daemon
cargo run -p mdt-cli -- register-dir custom-tools/ --dry-run

# Register manifests with a running metrodeck-daemon
cargo run -p mdt-cli -- register-dir custom-tools/ --core http://127.0.0.1:8420
```

---

## 4. Deep-Dive Reference Docs

- [**Extensions v2 Authoring Guide (`docs/EXTENSIONS.md`)**](../docs/EXTENSIONS.md) — Full manifest schema, `script` / `http` / `mcp_stdio` / `mcp_http` contracts, `extends_core`, Vault secrets, and SemVer upgrades.
- [**Standalone Rust Tool Providers (`docs/TOOLS.md`)**](../docs/TOOLS.md) — Building host-side Rust daemons using [`crates/mdt-sdk`](../crates/mdt-sdk).
- [**Permissions & 2-Phase Human Approval (`docs/TOOLS_AND_PERMISSIONS.md`)**](../docs/TOOLS_AND_PERMISSIONS.md) — How MetroDeck's deny-by-default prover and phone approval cards work.

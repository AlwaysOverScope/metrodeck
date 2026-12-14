# MetroDeck Machines: Availability, Agent Catalog, Kill Switch & Tiered Isolation

MetroDeck treats every computer you own or rent under one unified **Machine** philosophy:

- **This Machine** — Your laptop or desktop. Keep it local-only, or click **Host This Machine** to lend it to agents (always, or only **When Away** with instant cut-off when you return).
- **Direct Machines** — Remote Linux servers, workstations, or VPSes you add over SSH.
- **VM Orchestrators** — Hypervisors and container hosts (Proxmox VE, Docker/Podman, Cloud VMs) that spin up isolated VMs on demand.

Every Machine shares the exact same three plain-English controls:
1. **When can agents use this Machine?** (`Always` · `When Away` · `Finish & Stop` · `Cut Off` Kill Switch)
2. **How can agents use this Machine?** (`Browse Machine Catalog` · `Isolated Builds — Resources Only` · `Direct Machine SSH — Elevated`)
3. **Limits** (Max CPU %, Max Simultaneous Builds, Optional RAM Cap)

---

## 1. Core Use Cases

| Use Case | Recommended Mode & Tier | How It Works |
| --- | --- | --- |
| **Heavy Rust / Android / Docker Compiles** | `isolated_build` (Container / VM / SandboxDir) | Agent calls `operator_fleet_catalog(toolchain="rust")`, sees your 32-core homelab server has 48 GB free RAM, requests `isolated_build` permission via Inbox, and runs `cargo build --release` without slowing down your laptop. |
| **Away / Laptop Yield Mode** | `compute_mode: "idle_only"` + `reclaim_on_owner_active: true` | When you step away from your laptop or desktop, switch it to **Away / Idle Only** (`owner_present = false`). Agents can use its idle CPU/GPU. The instant you sit back down (or click **I'm Back · Reclaim Machine**), running agent jobs are terminated immediately and new jobs are blocked. |
| **Emergency Cut-Off (Kill Switch)** | `POST /api/v1/local-infra/kill-switch` or `/api/v1/infras/{id}/kill-switch` | One click in the **Machines** view immediately flips the host to `paused`, sends `SIGKILL` to the entire OS process group (`kill -KILL -<pgid>`) of every active agent compute job (including child `rustc`/`ld`/`gradle` processes), revokes active compute grants targeting that host, and notifies remote stations via `/infra/v1/compute/kill-switch`. |
| **Isolated Resource-Only VM / Container** | `isolated_build` (`vm` / `container` / `sandbox_dir`) | Agents borrow CPU/RAM/toolchains in a hardened container (`--cap-drop=ALL`, `--security-opt=no-new-privileges`, `--pids-limit=512`, `--network=none` by default, memory & CPU caps) or ephemeral `0700` workspace with stripped credentials. |
| **Elevated Direct Box SSH** | `direct_ssh` (Opt-in + Inbox Approval + Short TTL) | When an agent genuinely needs direct shell inspection on a remote box (e.g., debugging systemd services, checking host logs, managing local VMs), it requests `direct_ssh` elevation. Even when approved, **SSH private keys remain strictly in MetroDeck's Host-Brokered Vault** and are never exposed to the agent. |

---

## 2. Security Model & Threat Hardening

### Fail-Closed Least Privilege (`PolicyProver`)
Every layer is denied by default until explicitly authorized by the operator:
1. **Tier 0 — Catalog Discovery (`compute.catalog` / `compute.catalog.<infra_id>`)**:
   - Hosts default to `catalog_requires_approval: true`. Agents cannot enumerate gated machines until the operator approves catalog visibility via MetroDeck Inbox (`ApprovalKind::ComputeAccess`).
   - **Zero secret leakage**: Catalog payloads never expose raw `ssh_target`, SSH private keys, vault secret IDs, pairing tokens, or OIDC allowlists.
2. **Tier 1 — Isolated Build (`compute.exec.isolated.<infra_id>`)**:
   - Runs inside a hardened container, VM, or ephemeral `/tmp/mdt-compute/<job_id>` (`0700`) sandbox that is automatically deleted on exit.
   - **Environment scrubbing**: `sanitize_env_vars` strips dynamic linker injection (`LD_PRELOAD`, `LD_LIBRARY_PATH`, `DYLD_*`), shell hooks (`BASH_ENV`, `PROMPT_COMMAND`, `IFS`), SSH agent forwarding (`SSH_AUTH_SOCK`), and cloud/AI/vault secrets (`AWS_*`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GITHUB_TOKEN`, `BITWARDEN_*`, `VAULT_TOKEN`, `METRODECK_*`, `AE_*`).
   - **Artifact path validation**: `fetch_artifacts` strictly rejects absolute paths, `..` traversal, `~`, NUL bytes, and shell metacharacters.
3. **Tier 2 — Elevated Direct SSH (`compute.ssh.direct.<infra_id>`)**:
   - **Double opt-in**: Disabled on every host by default (`allow_direct_ssh: false`).
   - **No wildcard bypass**: Generic `"*"` capability allow rules are explicitly filtered out when evaluating `DirectSsh` — only an explicit `compute.ssh.direct.*` grant can authorize it.
   - **Mandatory finite TTL**: Direct SSH approvals can never be permanent (capped by `max_direct_ssh_ttl_secs`, default 30 minutes, hard max 24 hours).
   - **Host-brokered Vault SSH**: `metrodeck-daemon` resolves the SSH key from the configured Vault (Local/E2EE, Bitwarden, 1Password, HashiCorp Vault), writes an ephemeral `0600` key file guarded by a Rust `Drop` guard that unlinks it immediately on completion, and executes with `BatchMode=yes` and `StrictHostKeyChecking=accept-new`.

### Unconditional Kill Switch Precedence
The host availability & Kill Switch gate runs **before** and **independently of** `PolicyProver`:
- Engaging the Kill Switch sets `kill_switch_engaged = true` and `compute_mode = paused`.
- Active permission rules **cannot** override an engaged Kill Switch or `owner_present` state in `IdleOnly` mode.
- Process-group isolation (`Command::process_group(0)` on Unix) ensures `kill -KILL -<pgid>` terminates the entire build tree with zero orphaned compiler processes.
- Every catalog query, access request, grant, denial, job start/finish, and Kill Switch toggle is written to SQLite's immutable audit event log (`compute.*` events, viewable at `GET /api/v1/compute/audit`).

---

## 3. Agent Hardening & Discoverability

Agents spawned inside MetroDeck automatically learn how to use the **MetroDeck Operator Fleet** (distinct from any project's own runtime or data-center compute catalog) through two synchronized channels:
1. **MCP Server (`crates/metrodeck-server/src/mcp.rs`)**:
   - Exposes 5 native MCP tools: `operator_fleet_catalog`, `operator_fleet_request_access`, `operator_fleet_run`, `operator_fleet_job_status`, and `operator_fleet_cancel_job` (with legacy `compute_*` aliases accepted transparently for backwards compatibility).
   - Embeds Operator Fleet scope boundaries & kill-switch compliance rules in `initialize.instructions`.
2. **Isolated Agent Profile Rules (`crates/metrodeck-server/src/tmux.rs`)**:
   - Injects the **MetroDeck Operator Fleet** policy block into isolated `CLAUDE.md`, `GEMINI.md`, and `AGENTS.md` profiles.
   - Auto-allows the `mcp__metrodeck__operator_fleet_*` (and legacy `mcp__metrodeck__compute_*`) MCP tool names in isolated CLI configs while enforcing all real authorization, isolation, and Kill Switch checks strictly server-side in `metrodeck-daemon`.

---

## 4. API Reference

### Operator Control Plane (`/api/v1/*`)
- `GET /api/v1/compute/catalog` — Full operator fleet catalog with capabilities, availability, and recommendation scores.
- `GET /api/v1/compute/jobs` | `POST /api/v1/compute/jobs` — List or run compute jobs.
- `GET /api/v1/compute/jobs/{id}` | `DELETE /api/v1/compute/jobs/{id}` — Inspect or kill an active job.
- `GET /api/v1/compute/audit` — Recent `compute.*` security & execution audit trail.
- `GET /api/v1/local-infra/compute-policy` | `PUT /api/v1/local-infra/compute-policy` — Inspect/update local host mode, quotas, and isolation toggles.
- `POST /api/v1/local-infra/kill-switch` — Engage/disengage emergency Kill Switch on this PC/laptop.
- `POST /api/v1/local-infra/owner-activity` — Signal `owner_present: true | false` for Away/Idle-Only mode.
- `PUT /api/v1/infras/{id}/compute-policy` — Update compute policy on a Managed Station.
- `POST /api/v1/infras/{id}/kill-switch` — Engage/disengage Kill Switch on a Managed Station (propagates to `/infra/v1/compute/kill-switch`).

### Station-to-Station Protocol (`/infra/v1/compute/*`)
- `GET /infra/v1/compute/capabilities` — Advertise OS, arch, CPU cores, GPU, toolchains, and availability mode.
- `POST /infra/v1/compute/exec` — Authenticated isolated build execution (always restricted to `isolated_build` on the receiving host).
- `POST /infra/v1/compute/kill-switch` — Remote peer emergency cut-off trigger.

# Flexible Hosting Providers for `lock-ai`

`auto-entity` never forces a single homelab deployment topology. The `HostProvider` trait (`crates/ae-host`) provides a uniform `spin_up` / `spin_down` / `status` lifecycle across four backends:

| Provider | `provider` value | Best For | Requirements |
|---|---|---|---|
| **Local Bare-Metal** | `"local"` | Single Linux homelab server (no Docker overhead) | `lockai.service` (systemd) or local `lockai` binary |
| **Docker / Podman** | `"docker"` | Homelabs standardized on containers | `docker` or `podman` CLI (optional `/dev/kvm` passthrough) |
| **Proxmox VE** | `"proxmox"` | Full KVM isolation + Firecracker nested MicroVMs | PVE REST API token (`PVEAPIToken` via env var) + `lock-ai` VM template (e.g., VMID `9100`) |
| **Remote SSH** | `"ssh"` | Dedicated worker box over WireGuard / Tailscale | Key-based SSH + `lockai.service` |

## Single VM vs. Multi-VM Agent Topology

- **Single Shared VM (`multi_tenant_vm: true`)**: One `lock-ai` host runs multiple concurrent agent shells (`agy`, `claude`, `codex`) inside either a shared sandbox pod (`sandbox_id` reused so `planner`/`coder`/`reviewer` collaborate over `lock-ai`'s internal bus) or separate per-project `bwrap`/Firecracker sandboxes.
- **Multiple VMs (`multi_tenant_vm: false`)**: Register multiple `HostSpec`s (e.g., `pve-contract-a` on VMID `201`, `pve-game-b` on VMID `202`), bind each `Project.default_host_id`, and spin VMs up on demand or shut them down overnight via `POST /api/v1/hosts/{id}/up` and `/down`.

## Example: Registering a Proxmox VE `lock-ai` Host

```json
POST /api/v1/hosts
{
  "id": "pve-lockai-01",
  "name": "lockai-prod-01",
  "provider": "proxmox",
  "lockai_endpoint": "http://10.20.0.50:7700",
  "default_driver": "firecracker",
  "multi_tenant_vm": true,
  "config": {
    "api_url": "https://proxmox.lan:8006/api2/json",
    "node": "pve",
    "vmid": 201,
    "template_vmid": 9100,
    "vm_type": "qemu",
    "token_id": "auto-entity@pve!controller",
    "token_secret_env": "PVE_TOKEN_SECRET",
    "insecure_tls": true
  }
}
```

Then register `auto-entity` as a hot-loaded `lock-ai` external plugin:

```bash
curl -X POST http://127.0.0.1:8420/api/v1/hosts/pve-lockai-01/register-plugin
```

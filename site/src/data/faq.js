export const FAQ_ITEMS = [
  {
    q: "What is MetroDeck?",
    a: "MetroDeck is an open-source, self-hosted Rust control plane by AlwaysOverScope for supervising AI coding agents (Claude Code, Codex CLI, Antigravity) inside isolated sandboxes alongside homelab infrastructure like Proxmox VE and UPS power monitoring.",
  },
  {
    q: "How does MetroDeck keep AI agents safe?",
    a: "Every capability starts denied by default. Agents run inside zero-direct-internet lock-ai sandboxes (Firecracker microVMs, Bubblewrap, or QEMU) with isolated profiles that never read your personal ~/.claude, ~/.codex, or host API keys. Sensitive actions pause for your explicit approval before executing on the trusted host.",
  },
  {
    q: "Does MetroDeck work offline on the subway?",
    a: "Yes. MetroDeck uses a local SQLite outbox with UUIDv7 idempotency keys and resumable SSE streaming. You can queue prompts, tasks, and approvals with zero signal, and dropped mid-request retries never double-execute actions when signal returns.",
  },
  {
    q: "Which AI agents and hosting backends are supported?",
    a: "MetroDeck supports Claude Code, Codex CLI, and Antigravity across four hosting providers: local bare-metal Linux, Docker/Podman, Proxmox VE KVM/Firecracker, and remote SSH over NetBird, Tailscale, or WireGuard VPNs.",
  },
  {
    q: "Can I drop into a real terminal instead of using the UI?",
    a: "Yes. Every agent session runs inside a real, detached tmux session. You can supervise from the desktop or mobile UI, or run tmux attach locally or over SSH any time for direct CLI control — and sessions keep running even across restarts.",
  },
  {
    q: "Is MetroDeck free and open source?",
    a: "Yes. MetroDeck is dual-licensed under MIT OR Apache-2.0 with no cloud lock-in or token markup. You bring your own agent subscriptions and host everything yourself across Desktop (Tauri v2), Android, and internal LAN web.",
  },
];

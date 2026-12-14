// Mock fleet for the Machines design lab. Shape is a design-facing superset of
// ManagedInfraSpec + InfraNode + HostSpec, flattened into one "machine" model so
// concepts can be judged without wiring the daemon.

export type MachineRole = 'self' | 'host' | 'orchestrator' | 'node' | 'ups';

export type Health = 'healthy' | 'degraded' | 'offline' | 'warning' | 'critical' | 'installing' | 'failed';

export type Availability = 'active' | 'idle_only' | 'draining' | 'paused' | 'cut_off' | 'none';

export type OsKind = 'linux' | 'windows' | 'macos' | 'wsl' | 'container' | 'appliance';

export interface Capacity {
  cpuPct: number;
  cores: number;
  ramUsedGb: number;
  ramTotalGb: number;
  diskUsedGb: number;
  diskTotalGb: number;
}

export interface Machine {
  id: string;
  name: string;
  role: MachineRole;
  os: OsKind;
  arch: string;
  health: Health;
  availability: Availability;
  ownerPresent: boolean;
  endpoint: string;
  network: 'tailscale' | 'netbird' | 'lan' | 'public';
  auth: 'oidc' | 'pairing' | 'token' | 'none';
  allocation: 'shared' | 'isolated_vm' | 'per_project';
  capacity: Capacity | null;
  gpu: string | null;
  toolchains: string[];
  agents: number;
  jobs: number;
  version: string | null;
  lastSeen: string;
  strictMode: boolean;
  directSsh: boolean;
  coreDaemon: boolean;
  tags: string[];
  note: string | null;
  /** Rolling 24-sample CPU history, 0-100, newest last. */
  history: number[];
  battery: { chargePct: number; runtimeMin: number; onBattery: boolean; loadPct: number } | null;
}

function wave(seed: number, base: number, amp: number): number[] {
  const out: number[] = [];
  let x = seed;
  for (let i = 0; i < 24; i += 1) {
    x = (x * 9301 + 49297) % 233280;
    const noise = (x / 233280 - 0.5) * amp;
    out.push(Math.max(1, Math.min(100, Math.round(base + Math.sin(i / 3 + seed) * amp * 0.6 + noise))));
  }
  return out;
}

export const FLEET: Machine[] = [
  {
    id: 'local-pc',
    name: 'aurora-desk',
    role: 'self',
    os: 'windows',
    arch: 'x86_64',
    health: 'healthy',
    availability: 'idle_only',
    ownerPresent: true,
    endpoint: '127.0.0.1:8420',
    network: 'tailscale',
    auth: 'oidc',
    allocation: 'shared',
    capacity: { cpuPct: 34, cores: 16, ramUsedGb: 21.4, ramTotalGb: 64, diskUsedGb: 780, diskTotalGb: 2000 },
    gpu: 'RTX 4080 · 16 GB',
    toolchains: ['rust', 'node', 'docker', 'android-sdk'],
    agents: 3,
    jobs: 1,
    version: '0.2.29',
    lastSeen: 'now',
    strictMode: false,
    directSsh: false,
    coreDaemon: true,
    tags: ['primary', 'desktop'],
    note: 'Owner is active — agents deferred until away',
    history: wave(2, 30, 26),
    battery: null,
  },
  {
    id: 'local-wsl',
    name: 'aurora-desk · WSL (Ubuntu 24.04)',
    role: 'self',
    os: 'wsl',
    arch: 'x86_64',
    health: 'healthy',
    availability: 'active',
    ownerPresent: true,
    endpoint: 'unix:///run/metrodeck.sock',
    network: 'lan',
    auth: 'none',
    allocation: 'shared',
    capacity: { cpuPct: 58, cores: 12, ramUsedGb: 14.8, ramTotalGb: 32, diskUsedGb: 210, diskTotalGb: 512 },
    gpu: null,
    toolchains: ['rust', 'node', 'docker'],
    agents: 2,
    jobs: 2,
    version: '0.2.29',
    lastSeen: 'now',
    strictMode: false,
    directSsh: false,
    coreDaemon: true,
    tags: ['build'],
    note: null,
    history: wave(7, 55, 30),
    battery: null,
  },
  {
    id: 'homelab-01',
    name: 'homelab-01',
    role: 'host',
    os: 'linux',
    arch: 'x86_64',
    health: 'healthy',
    availability: 'active',
    ownerPresent: false,
    endpoint: 'homelab-01.tail9c2f.ts.net:8420',
    network: 'tailscale',
    auth: 'oidc',
    allocation: 'per_project',
    capacity: { cpuPct: 71, cores: 32, ramUsedGb: 92, ramTotalGb: 128, diskUsedGb: 1400, diskTotalGb: 4000 },
    gpu: null,
    toolchains: ['rust', 'node', 'docker', 'zig'],
    agents: 6,
    jobs: 4,
    version: '0.2.29',
    lastSeen: '2s ago',
    strictMode: true,
    directSsh: false,
    coreDaemon: true,
    tags: ['homelab', 'ci'],
    note: null,
    history: wave(11, 68, 24),
    battery: null,
  },
  {
    id: 'homelab-02',
    name: 'homelab-02',
    role: 'host',
    os: 'linux',
    arch: 'aarch64',
    health: 'degraded',
    availability: 'draining',
    ownerPresent: false,
    endpoint: 'homelab-02.tail9c2f.ts.net:8420',
    network: 'tailscale',
    auth: 'oidc',
    allocation: 'shared',
    capacity: { cpuPct: 94, cores: 8, ramUsedGb: 15.1, ramTotalGb: 16, diskUsedGb: 420, diskTotalGb: 512 },
    gpu: null,
    toolchains: ['rust', 'node'],
    agents: 2,
    jobs: 3,
    version: '0.2.28',
    lastSeen: '4s ago',
    strictMode: false,
    directSsh: true,
    coreDaemon: true,
    tags: ['homelab', 'arm'],
    note: 'Memory pressure — finishing current builds, no new jobs',
    history: wave(5, 88, 18),
    battery: null,
  },
  {
    id: 'hetzner-cpx51',
    name: 'hetzner-cpx51',
    role: 'host',
    os: 'linux',
    arch: 'x86_64',
    health: 'healthy',
    availability: 'active',
    ownerPresent: false,
    endpoint: '116.203.44.19:8420',
    network: 'public',
    auth: 'token',
    allocation: 'isolated_vm',
    capacity: { cpuPct: 12, cores: 16, ramUsedGb: 6.2, ramTotalGb: 32, diskUsedGb: 90, diskTotalGb: 360 },
    gpu: null,
    toolchains: ['rust', 'node', 'docker'],
    agents: 1,
    jobs: 0,
    version: '0.2.29',
    lastSeen: '1s ago',
    strictMode: false,
    directSsh: false,
    coreDaemon: true,
    tags: ['cloud', 'burst'],
    note: null,
    history: wave(3, 14, 16),
    battery: null,
  },
  {
    id: 'studio-mbp',
    name: 'studio-mbp',
    role: 'host',
    os: 'macos',
    arch: 'aarch64',
    health: 'offline',
    availability: 'none',
    ownerPresent: false,
    endpoint: 'studio-mbp.tail9c2f.ts.net:8420',
    network: 'tailscale',
    auth: 'oidc',
    allocation: 'shared',
    capacity: null,
    gpu: 'M3 Max · 40-core',
    toolchains: ['rust', 'node', 'xcode'],
    agents: 0,
    jobs: 0,
    version: '0.2.27',
    lastSeen: '6h ago',
    strictMode: false,
    directSsh: false,
    coreDaemon: false,
    tags: ['laptop'],
    note: 'Open MetroDeck on this Mac and start hosting to make it reachable',
    history: [],
    battery: null,
  },
  {
    id: 'rack-node-7',
    name: 'rack-node-7',
    role: 'host',
    os: 'linux',
    arch: 'x86_64',
    health: 'installing',
    availability: 'none',
    ownerPresent: false,
    endpoint: '10.0.4.27:8420',
    network: 'lan',
    auth: 'pairing',
    allocation: 'shared',
    capacity: null,
    gpu: null,
    toolchains: [],
    agents: 0,
    jobs: 0,
    version: null,
    lastSeen: '12s ago',
    strictMode: false,
    directSsh: false,
    coreDaemon: false,
    tags: ['provisioning'],
    note: 'Step 3 of 5 — installing runtime dependencies',
    history: [],
    battery: null,
  },
  {
    id: 'edge-pi',
    name: 'edge-pi',
    role: 'host',
    os: 'linux',
    arch: 'aarch64',
    health: 'failed',
    availability: 'none',
    ownerPresent: false,
    endpoint: '10.0.4.51:8420',
    network: 'lan',
    auth: 'pairing',
    allocation: 'shared',
    capacity: null,
    gpu: null,
    toolchains: [],
    agents: 0,
    jobs: 0,
    version: null,
    lastSeen: '3m ago',
    strictMode: false,
    directSsh: false,
    coreDaemon: false,
    tags: [],
    note: 'ssh: handshake failed — permission denied (publickey)',
    history: [],
    battery: null,
  },
  {
    id: 'proxmox-ve',
    name: 'proxmox-ve',
    role: 'orchestrator',
    os: 'appliance',
    arch: 'x86_64',
    health: 'healthy',
    availability: 'active',
    ownerPresent: false,
    endpoint: 'pve.lan:8006',
    network: 'lan',
    auth: 'token',
    allocation: 'isolated_vm',
    capacity: { cpuPct: 46, cores: 48, ramUsedGb: 118, ramTotalGb: 256, diskUsedGb: 3100, diskTotalGb: 8000 },
    gpu: null,
    toolchains: ['qemu', 'lxc'],
    agents: 0,
    jobs: 7,
    version: '8.2.4',
    lastSeen: '3s ago',
    strictMode: false,
    directSsh: false,
    coreDaemon: false,
    tags: ['hypervisor'],
    note: '7 live VMs · capacity for 5 more',
    history: wave(13, 44, 22),
    battery: null,
  },
  {
    id: 'docker-sandbox',
    name: 'docker-sandbox',
    role: 'orchestrator',
    os: 'container',
    arch: 'x86_64',
    health: 'healthy',
    availability: 'active',
    ownerPresent: false,
    endpoint: 'unix:///var/run/docker.sock',
    network: 'lan',
    auth: 'none',
    allocation: 'isolated_vm',
    capacity: { cpuPct: 23, cores: 16, ramUsedGb: 9.4, ramTotalGb: 64, diskUsedGb: 240, diskTotalGb: 1000 },
    gpu: null,
    toolchains: ['docker', 'podman'],
    agents: 0,
    jobs: 2,
    version: '27.3.1',
    lastSeen: '1s ago',
    strictMode: false,
    directSsh: false,
    coreDaemon: false,
    tags: ['sandbox'],
    note: null,
    history: wave(17, 22, 18),
    battery: null,
  },
  {
    id: 'nas-truenas',
    name: 'nas-truenas',
    role: 'node',
    os: 'appliance',
    arch: 'x86_64',
    health: 'warning',
    availability: 'none',
    ownerPresent: false,
    endpoint: '10.0.4.10',
    network: 'lan',
    auth: 'token',
    allocation: 'shared',
    capacity: { cpuPct: 18, cores: 8, ramUsedGb: 28, ramTotalGb: 32, diskUsedGb: 17800, diskTotalGb: 20000 },
    gpu: null,
    toolchains: [],
    agents: 0,
    jobs: 0,
    version: null,
    lastSeen: '8s ago',
    strictMode: false,
    directSsh: false,
    coreDaemon: false,
    tags: ['storage'],
    note: 'Pool at 89% — snapshots will start failing soon',
    history: wave(19, 18, 10),
    battery: null,
  },
  {
    id: 'ups-rack',
    name: 'rack-ups',
    role: 'ups',
    os: 'appliance',
    arch: '—',
    health: 'critical',
    availability: 'none',
    ownerPresent: false,
    endpoint: '10.0.4.2:3493',
    network: 'lan',
    auth: 'none',
    allocation: 'shared',
    capacity: null,
    gpu: null,
    toolchains: [],
    agents: 0,
    jobs: 0,
    version: null,
    lastSeen: '2s ago',
    strictMode: false,
    directSsh: false,
    coreDaemon: false,
    tags: ['power'],
    note: 'On battery since 14:02 — shutdown sequence at 20%',
    history: [],
    battery: { chargePct: 38, runtimeMin: 11, onBattery: true, loadPct: 62 },
  },
];

export const ROLE_LABEL: Record<MachineRole, string> = {
  self: 'This machine',
  host: 'Host',
  orchestrator: 'Orchestrator',
  node: 'Monitored node',
  ups: 'Power',
};

export const AVAILABILITY_LABEL: Record<Availability, string> = {
  active: 'Accepting work',
  idle_only: 'When away',
  draining: 'Finishing builds',
  paused: 'Paused',
  cut_off: 'Cut off',
  none: 'Not a compute host',
};

export const HEALTH_LABEL: Record<Health, string> = {
  healthy: 'Online',
  degraded: 'Degraded',
  offline: 'Offline',
  warning: 'Warning',
  critical: 'Critical',
  installing: 'Installing',
  failed: 'Setup failed',
};

export function healthTone(h: Health): 'emerald' | 'amber' | 'rose' | 'cyan' | 'muted' {
  if (h === 'healthy') return 'emerald';
  if (h === 'degraded' || h === 'warning') return 'amber';
  if (h === 'critical' || h === 'failed') return 'rose';
  if (h === 'installing') return 'cyan';
  return 'muted';
}

export function loadTone(pct: number): 'emerald' | 'amber' | 'rose' {
  if (pct >= 90) return 'rose';
  if (pct >= 70) return 'amber';
  return 'emerald';
}

export function pct(used: number, total: number): number {
  if (!total) return 0;
  return Math.min(100, Math.round((used / total) * 100));
}

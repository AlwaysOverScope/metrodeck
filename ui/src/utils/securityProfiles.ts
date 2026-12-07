/**
 * Session security profiles — the single vocabulary MetroDeck uses to describe how much a
 * session is allowed to do. Replaces the old Default / Auto / YOLO toggle wording everywhere.
 *
 * Each profile maps onto the daemon's `permission_mode` (`default` | `auto` | `yolo`), which
 * the ACP spawner translates into CLI permission flags for AGY, Claude, and Codex.
 */

export type SecurityProfileId = 'isolated' | 'guarded' | 'spicy';

export type AgentPermissionMode = 'default' | 'auto' | 'yolo';

export interface SecurityProfile {
  id: SecurityProfileId;
  /** Stable two-digit index used as the visual marker in pickers. */
  index: string;
  title: string;
  /** Short all-caps qualifier shown next to the title. */
  tag: string;
  blurb: string;
  permissionMode: AgentPermissionMode;
  /** Accent token driving the picker's colour treatment. */
  accent: 'cyan' | 'violet' | 'amber';
  /**
   * True when the profile's promise depends on the session landing in its own sandbox/VM.
   * The spawn panel warns when such a profile is paired with a shared-host target.
   */
  needsSandbox: boolean;
}

export const SECURITY_PROFILES: SecurityProfile[] = [
  {
    id: 'isolated',
    index: '01',
    title: 'Isolated',
    tag: 'LOCKED DOWN',
    blurb:
      'Zero direct internet, workspace-only mount, and no host secrets inside Firecracker, Bubblewrap, or QEMU.',
    permissionMode: 'default',
    accent: 'cyan',
    needsSandbox: true,
  },
  {
    id: 'guarded',
    index: '02',
    title: 'Guarded',
    tag: 'SCOPED GRANTS',
    blurb:
      'Inspect repos and allowlisted docs freely; privileged tools pause for 1-tap approval with time-boxed TTL grants.',
    permissionMode: 'auto',
    accent: 'violet',
    needsSandbox: false,
  },
  {
    id: 'spicy',
    index: '03',
    title: 'Spicy',
    tag: 'UNRESTRICTED',
    blurb:
      'Skip the sandbox and prompts on trusted repos or dedicated VMs for maximum speed with zero friction.',
    permissionMode: 'yolo',
    accent: 'amber',
    needsSandbox: false,
  },
];

export const DEFAULT_SECURITY_PROFILE: SecurityProfileId = 'isolated';

export function securityProfile(id: SecurityProfileId): SecurityProfile {
  return SECURITY_PROFILES.find((p) => p.id === id) ?? SECURITY_PROFILES[1];
}

/**
 * Resolve a stored session back to a profile. `plan` and any unrecognised mode fall back to
 * Guarded, which is the closest "pauses before doing anything privileged" behaviour.
 */
export function securityProfileFromSession(session: {
  permission_mode?: string | null;
  yolo?: boolean;
}): SecurityProfile {
  if (session.yolo) return securityProfile('spicy');
  switch ((session.permission_mode ?? '').trim().toLowerCase()) {
    case 'yolo':
      return securityProfile('spicy');
    case 'default':
      return securityProfile('isolated');
    case 'auto':
    case 'plan':
      return securityProfile('guarded');
    default:
      return securityProfile(DEFAULT_SECURITY_PROFILE);
  }
}

/**
 * Pure helpers for deciding when a machine row in the Machines list should render an active
 * `Updating` state (covering both local daemon/desktop updates and remote peer updates).
 */

export interface InfraUpdateTrackerEntry {
  startedAt: number;
  phase: 'requesting' | 'applying' | 'restarting';
  message?: string | null;
  previousVersion?: string | null;
}

export interface MachineUpdateDisplay {
  updating: boolean;
  label: string;
  note: string | null;
}

const ACTIVE_UPDATE_STATES = new Set([
  'checking',
  'downloading',
  'pulling',
  'building',
  'installing',
  'updating',
  'updating_restarting',
  'restarting',
  'requesting',
]);

/** Safety ceiling so a crashed/aborted remote update can never remain stuck as Updating forever. */
export const REMOTE_UPDATE_STATE_TTL_MS = 3 * 60 * 1000;

export function isActiveUpdateJobState(state: string | null | undefined): boolean {
  const norm = (state ?? '').trim().toLowerCase();
  return Boolean(norm && ACTIVE_UPDATE_STATES.has(norm));
}

export function isRemoteUpdateInProgressStatus(
  status: string | null | undefined,
  restartScheduled?: boolean | null,
  updated?: boolean | null,
  autoRestart?: boolean | null
): boolean {
  if (restartScheduled) return true;
  const norm = (status ?? '').trim().toLowerCase();
  if (norm && ACTIVE_UPDATE_STATES.has(norm)) return true;
  if (updated && autoRestart !== false) return true;
  return false;
}

export function resolveInfraRowUpdateState(opts: {
  updatingEntry?: InfraUpdateTrackerEntry | null;
  metadataUpdateState?: string | null;
  metadataUpdateStartedAt?: string | null;
  metadataUpdateMessage?: string | null;
  nowMs?: number;
}): MachineUpdateDisplay {
  const now = opts.nowMs ?? Date.now();
  const entry = opts.updatingEntry ?? null;
  if (entry && now - entry.startedAt < REMOTE_UPDATE_STATE_TTL_MS) {
    const fallbackNote =
      entry.phase === 'restarting'
        ? 'Restarting machine to activate update…'
        : 'Applying update…';
    return {
      updating: true,
      label: 'Updating',
      note: entry.message?.trim() || fallbackNote,
    };
  }

  if (isActiveUpdateJobState(opts.metadataUpdateState)) {
    const parsedStarted = opts.metadataUpdateStartedAt
      ? Date.parse(opts.metadataUpdateStartedAt)
      : NaN;
    const isFresh =
      !Number.isFinite(parsedStarted) || now - parsedStarted < REMOTE_UPDATE_STATE_TTL_MS;
    if (isFresh) {
      const stateNorm = (opts.metadataUpdateState ?? '').trim().toLowerCase();
      const fallbackNote =
        stateNorm === 'restarting' || stateNorm === 'updating_restarting'
          ? 'Restarting machine to activate update…'
          : 'Applying update…';
      return {
        updating: true,
        label: 'Updating',
        note: opts.metadataUpdateMessage?.trim() || fallbackNote,
      };
    }
  }

  return { updating: false, label: '', note: null };
}

export function resolveSelfRowUpdateState(opts: {
  jobState?: string | null;
  jobMessage?: string | null;
  restartInFlight?: boolean;
  desktopUpdateInFlight?: boolean;
}): MachineUpdateDisplay {
  if (opts.desktopUpdateInFlight) {
    return {
      updating: true,
      label: 'Updating',
      note: 'Installing MetroDeck Desktop update…',
    };
  }
  if (isActiveUpdateJobState(opts.jobState)) {
    return {
      updating: true,
      label: 'Updating',
      note: opts.jobMessage?.trim() || 'Installing update…',
    };
  }
  if (opts.restartInFlight) {
    return {
      updating: true,
      label: 'Updating',
      note: 'Restarting to activate update…',
    };
  }
  return { updating: false, label: '', note: null };
}

import { normalizeNotificationLevel, type NotificationLevel } from './notificationChime.ts';

export type SessionNotificationTone = 'emerald' | 'amber' | 'rose' | 'cyan';

export interface SessionNotificationAlert {
  id: string;
  agentId: string | null;
  agentName: string | null;
  projectId: string | null;
  title: string;
  body: string;
  level: NotificationLevel;
  createdAt: string;
  receivedAtMs: number;
}

export interface AgentLookupEntry {
  entity_id: string;
  name?: string | null;
  project_id?: string | null;
}

export interface ProjectNotificationSummary {
  projectId: string;
  count: number;
  tone: SessionNotificationTone;
  level: NotificationLevel;
  latest: SessionNotificationAlert;
  sessionNames: string[];
  tooltip: string;
  /** Most recent notifying session ID in this project (for 1-click jump). */
  jumpAgentId: string | null;
}

const MAX_ACTIVE_ALERTS = 50;

const LEVEL_RANK: Record<NotificationLevel, number> = {
  error: 4,
  attention: 3,
  warning: 2,
  done: 1,
  info: 0,
};

export function notificationLevelTone(level: NotificationLevel): SessionNotificationTone {
  switch (level) {
    case 'error':
      return 'rose';
    case 'attention':
    case 'warning':
      return 'amber';
    case 'done':
      return 'emerald';
    default:
      return 'cyan';
  }
}

export function sessionNotificationBadgeLabel(level: NotificationLevel): string {
  switch (level) {
    case 'error':
      return 'error';
    case 'attention':
      return 'attention';
    case 'warning':
      return 'warning';
    default:
      return 'notified';
  }
}

function cleanString(v: unknown): string | null {
  if (typeof v !== 'string') return null;
  const trimmed = v.trim();
  return trimmed.length > 0 ? trimmed : null;
}

/**
 * Extract a second-layer session/project notification alert from a `notification.created`
 * SSE event payload so the UI can show which session (and project tab) triggered the beep.
 */
export function extractSessionNotificationAlert(
  event: {
    event_id?: string;
    seq?: number;
    entity_id?: string | null;
    project_id?: string | null;
    created_at?: string;
    payload?: Record<string, unknown> | null;
  },
  agents: ReadonlyArray<AgentLookupEntry>,
  nowMs = Date.now()
): SessionNotificationAlert | null {
  const payload =
    event.payload && typeof event.payload === 'object'
      ? (event.payload as Record<string, unknown>)
      : null;
  if (!payload) return null;

  const data =
    payload.data && typeof payload.data === 'object'
      ? (payload.data as Record<string, unknown>)
      : {};

  const agentId = cleanString(data.agent_id) ?? cleanString(event.entity_id);
  const matchedAgent = agentId ? agents.find((a) => a.entity_id === agentId) : undefined;
  const projectId =
    cleanString(data.project_id) ??
    cleanString(event.project_id) ??
    cleanString(matchedAgent?.project_id);

  // Ignore global notifications that are not tied to any session or project.
  if (!agentId && !projectId) return null;

  const agentName = cleanString(matchedAgent?.name) ?? cleanString(data.sender_label);
  const title = cleanString(payload.title) ?? 'MetroDeck Notification';
  const body = cleanString(payload.body) ?? '';
  const level = normalizeNotificationLevel(
    data.level ??
      (payload.priority === 'urgent'
        ? 'attention'
        : payload.priority === 'high'
          ? 'warning'
          : 'info')
  );
  const id = cleanString(payload.id) ?? cleanString(event.event_id) ?? String(event.seq ?? nowMs);
  const createdAt =
    cleanString(payload.created_at) ?? cleanString(event.created_at) ?? new Date(nowMs).toISOString();

  return {
    id,
    agentId,
    agentName,
    projectId,
    title,
    body,
    level,
    createdAt,
    receivedAtMs: nowMs,
  };
}

/**
 * Insert or update an unacknowledged notification alert.
 * Keeps at most one active alert per session (or one project-only alert per project)
 * so repeated notifications from the same session update cleanly in place.
 */
export function upsertSessionNotificationAlert(
  alerts: ReadonlyArray<SessionNotificationAlert>,
  incoming: SessionNotificationAlert
): SessionNotificationAlert[] {
  const filtered = alerts.filter((existing) => {
    if (incoming.agentId && existing.agentId) {
      return existing.agentId !== incoming.agentId;
    }
    if (!incoming.agentId && !existing.agentId && incoming.projectId) {
      return existing.projectId !== incoming.projectId;
    }
    return existing.id !== incoming.id;
  });
  return [incoming, ...filtered].slice(0, MAX_ACTIVE_ALERTS);
}

export function acknowledgeSessionAlert(
  alerts: ReadonlyArray<SessionNotificationAlert>,
  agentId: string | null | undefined
): SessionNotificationAlert[] {
  const id = cleanString(agentId);
  if (!id) return alerts as SessionNotificationAlert[];
  if (!alerts.some((a) => a.agentId === id)) return alerts as SessionNotificationAlert[];
  return alerts.filter((a) => a.agentId !== id);
}

/**
 * Clear project-level notifications that have no owning session (e.g. SpecFlow task alerts)
 * when the user switches into that project tab, while keeping session-specific alerts active
 * until the user actually clicks or interacts with the notifying session.
 */
export function acknowledgeProjectOnlyAlerts(
  alerts: ReadonlyArray<SessionNotificationAlert>,
  projectId: string | null | undefined
): SessionNotificationAlert[] {
  const pid = cleanString(projectId);
  if (!pid) return alerts as SessionNotificationAlert[];
  if (!alerts.some((a) => a.agentId === null && a.projectId === pid)) {
    return alerts as SessionNotificationAlert[];
  }
  return alerts.filter((a) => !(a.agentId === null && a.projectId === pid));
}

export function getSessionAlert(
  alerts: ReadonlyArray<SessionNotificationAlert>,
  agentId: string | null | undefined
): SessionNotificationAlert | null {
  const id = cleanString(agentId);
  if (!id) return null;
  return alerts.find((a) => a.agentId === id) ?? null;
}

export function formatSessionNotificationTooltip(
  alert: SessionNotificationAlert,
  liveAgentName?: string | null
): string {
  const who = cleanString(liveAgentName) ?? alert.agentName ?? 'Session';
  const snippet =
    alert.body.length > 140 ? `${alert.body.slice(0, 139).trimEnd()}…` : alert.body;
  return snippet
    ? `Notified by ${who}: "${alert.title}" — ${snippet}`
    : `Notified by ${who}: "${alert.title}"`;
}

export function summarizeProjectAlerts(
  alerts: ReadonlyArray<SessionNotificationAlert>,
  projectId: string | null | undefined,
  agents: ReadonlyArray<AgentLookupEntry>
): ProjectNotificationSummary | null {
  const pid = cleanString(projectId);
  if (!pid) return null;

  const matching: SessionNotificationAlert[] = [];
  for (const alert of alerts) {
    const resolvedPid =
      alert.projectId ??
      (alert.agentId
        ? cleanString(agents.find((a) => a.entity_id === alert.agentId)?.project_id)
        : null);
    if (resolvedPid === pid) {
      matching.push(alert);
    }
  }
  if (matching.length === 0) return null;

  // Alerts are stored newest-first; pick highest-severity level for color tone.
  const latest = matching[0];
  let highestLevel: NotificationLevel = latest.level;
  for (const a of matching) {
    if (LEVEL_RANK[a.level] > LEVEL_RANK[highestLevel]) {
      highestLevel = a.level;
    }
  }

  const sessionNames: string[] = [];
  for (const a of matching) {
    const liveName = a.agentId
      ? cleanString(agents.find((ag) => ag.entity_id === a.agentId)?.name)
      : null;
    const label = liveName ?? a.agentName ?? (a.agentId ? a.agentId : 'Project');
    if (!sessionNames.includes(label)) {
      sessionNames.push(label);
    }
  }

  const jumpAgentId = matching.find((a) => a.agentId !== null)?.agentId ?? null;
  const tooltip =
    matching.length === 1
      ? formatSessionNotificationTooltip(latest, sessionNames[0])
      : `Notified by ${sessionNames.slice(0, 3).join(', ')}${sessionNames.length > 3 ? ` +${sessionNames.length - 3}` : ''} (${matching.length} alerts) — Latest: "${latest.title}"`;

  return {
    projectId: pid,
    count: matching.length,
    tone: notificationLevelTone(highestLevel),
    level: highestLevel,
    latest,
    sessionNames,
    tooltip,
    jumpAgentId,
  };
}

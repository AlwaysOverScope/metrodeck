import test from 'node:test';
import assert from 'node:assert/strict';
import {
  acknowledgeProjectOnlyAlerts,
  acknowledgeSessionAlert,
  extractSessionNotificationAlert,
  formatSessionNotificationTooltip,
  getSessionAlert,
  notificationLevelTone,
  sessionNotificationBadgeLabel,
  summarizeProjectAlerts,
  upsertSessionNotificationAlert,
} from '../src/utils/sessionNotifications.ts';

const AGENTS = [
  { entity_id: 'agt-backend', name: 'Backend Worker', project_id: 'proj-a' },
  { entity_id: 'agt-ui', name: 'UI Polish', project_id: 'proj-a' },
  { entity_id: 'agt-dc', name: 'DC Claude A', project_id: 'proj-b' },
];

test('extractSessionNotificationAlert resolves agent name and project from live agents', () => {
  const alert = extractSessionNotificationAlert(
    {
      event_id: 'ev-1',
      payload: {
        id: 'notif_1',
        title: 'PR #188 merged',
        body: 'All CI checks passed and merged to main.',
        priority: 'normal',
        data: {
          source: 'mcp_notify_user',
          level: 'done',
          agent_id: 'agt-backend',
          sender_label: 'Stale Name',
        },
      },
    },
    AGENTS,
    1_700_000_000_000
  );

  assert.ok(alert);
  assert.equal(alert.agentId, 'agt-backend');
  assert.equal(alert.agentName, 'Backend Worker');
  assert.equal(alert.projectId, 'proj-a');
  assert.equal(alert.level, 'done');
  assert.equal(notificationLevelTone(alert.level), 'emerald');
  assert.equal(sessionNotificationBadgeLabel(alert.level), 'notified');
});

test('extractSessionNotificationAlert ignores global notifications with neither session nor project', () => {
  const alert = extractSessionNotificationAlert(
    {
      event_id: 'ev-global',
      payload: {
        id: 'notif_global',
        title: 'System update ready',
        body: 'v0.2.33 available',
        data: { level: 'info' },
      },
    },
    AGENTS
  );
  assert.equal(alert, null);
});

test('upsert deduplicates per session while preserving other sessions and summarizes project tabs by severity', () => {
  const a1 = extractSessionNotificationAlert(
    {
      payload: {
        id: 'n1',
        title: 'Build finished',
        body: 'Green',
        data: { level: 'done', agent_id: 'agt-backend', project_id: 'proj-a' },
      },
    },
    AGENTS,
    1000
  )!;
  const a2 = extractSessionNotificationAlert(
    {
      payload: {
        id: 'n2',
        title: 'Need approval for prod deploy',
        body: 'Waiting on your go-ahead',
        data: { level: 'attention', agent_id: 'agt-ui', project_id: 'proj-a' },
      },
    },
    AGENTS,
    2000
  )!;
  const a1Updated = extractSessionNotificationAlert(
    {
      payload: {
        id: 'n3',
        title: 'Tests re-verified',
        body: 'Ready to review',
        data: { level: 'done', agent_id: 'agt-backend', project_id: 'proj-a' },
      },
    },
    AGENTS,
    3000
  )!;

  let alerts = upsertSessionNotificationAlert([], a1);
  alerts = upsertSessionNotificationAlert(alerts, a2);
  alerts = upsertSessionNotificationAlert(alerts, a1Updated);

  assert.equal(alerts.length, 2);
  assert.equal(getSessionAlert(alerts, 'agt-backend')?.title, 'Tests re-verified');
  assert.equal(getSessionAlert(alerts, 'agt-ui')?.level, 'attention');

  const summary = summarizeProjectAlerts(alerts, 'proj-a', AGENTS);
  assert.ok(summary);
  assert.equal(summary.count, 2);
  // Severity takes precedence over recency for tab tone (attention -> amber > done -> emerald)
  assert.equal(summary.tone, 'amber');
  assert.equal(summary.level, 'attention');
  assert.equal(summary.jumpAgentId, 'agt-backend');
  assert.deepEqual(summary.sessionNames, ['Backend Worker', 'UI Polish']);
  assert.match(summary.tooltip, /Notified by Backend Worker, UI Polish \(2 alerts\)/);

  // Acknowledging one session leaves the other active
  alerts = acknowledgeSessionAlert(alerts, 'agt-ui');
  const afterAck = summarizeProjectAlerts(alerts, 'proj-a', AGENTS);
  assert.ok(afterAck);
  assert.equal(afterAck.count, 1);
  assert.equal(afterAck.tone, 'emerald');
  assert.match(afterAck.tooltip, /Notified by Backend Worker: "Tests re-verified"/);

  // Acknowledging the last session clears the project tab indicator completely
  alerts = acknowledgeSessionAlert(alerts, 'agt-backend');
  assert.equal(summarizeProjectAlerts(alerts, 'proj-a', AGENTS), null);
});

test('project-only notifications light up project tab and clear when switching into the project', () => {
  const sfAlert = extractSessionNotificationAlert(
    {
      payload: {
        id: 'n-sf',
        title: 'SpecFlow Done Exploring — Auth.md',
        body: 'Summary ready',
        data: { source: 'specflow_task', level: 'done', project_id: 'proj-b' },
      },
    },
    AGENTS,
    5000
  )!;
  const sessionAlert = extractSessionNotificationAlert(
    {
      payload: {
        id: 'n-dc',
        title: 'Router check done',
        body: '',
        data: { level: 'info', agent_id: 'agt-dc', project_id: 'proj-b' },
      },
    },
    AGENTS,
    6000
  )!;

  let alerts = upsertSessionNotificationAlert([], sfAlert);
  alerts = upsertSessionNotificationAlert(alerts, sessionAlert);
  assert.equal(summarizeProjectAlerts(alerts, 'proj-b', AGENTS)?.count, 2);

  // Switching to proj-b clears only the project-level SpecFlow alert; DC Claude A stays notified until viewed
  alerts = acknowledgeProjectOnlyAlerts(alerts, 'proj-b');
  const remaining = summarizeProjectAlerts(alerts, 'proj-b', AGENTS);
  assert.ok(remaining);
  assert.equal(remaining.count, 1);
  assert.equal(remaining.jumpAgentId, 'agt-dc');
  assert.equal(
    formatSessionNotificationTooltip(sessionAlert, 'DC Claude A'),
    'Notified by DC Claude A: "Router check done"'
  );
});

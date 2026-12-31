import test from 'node:test';
import assert from 'node:assert/strict';
import {
  formatPromptPreview,
  parsePromptMessage,
  parsePromptMessageSegments,
} from '../src/utils/specialChatMessages.ts';

test('normal user messages remain untouched and never false-positive on brackets', () => {
  for (const msg of [
    'Fix the diff viewer alignment please',
    '[TODO] check login flow',
    '[1, 2, 3] is the array we expect',
  ]) {
    const parsed = parsePromptMessage(msg);
    assert.equal(parsed.special, null);
    assert.equal(parsed.systemNotice, null);
    assert.equal(parsed.cleanText, msg);
    const preview = formatPromptPreview(msg);
    assert.equal(preview.isSpecial, false);
    assert.equal(preview.prefix, 'You');
  }
});

test('parses Code Review approved, changes requested, and execution failed messages', () => {
  const approved = parsePromptMessage(
    '[MetroDeck Code Review APPROVED] "Add MCP Servers" on branch \'ae/mcp-123\' (PR created: https://github.com/org/repo/pull/30).\n\nOperator note:\nNow start PR #2\n\nPlease act on the operator\'s note right away.'
  );
  assert.equal(approved.special?.kind, 'code_review');
  assert.equal(approved.special?.tone, 'emerald');
  assert.equal(approved.special?.subBadge, 'Approved');
  assert.equal(approved.special?.title, 'Add MCP Servers');
  assert.equal(approved.special?.meta, 'ae/mcp-123');
  assert.match(approved.special?.body ?? '', /PR created/);
  assert.match(approved.special?.body ?? '', /Now start PR #2/);

  const changes = parsePromptMessage(
    '[MetroDeck Code Review — Changes Requested] "Diff Viewer" on branch \'ae/diff-9\' -> \'main\' needs changes:\n\nAdd split view and line numbers.\n\nPlease address this feedback on branch \'ae/diff-9\' and call submit_code_review when ready.'
  );
  assert.equal(changes.special?.kind, 'code_review');
  assert.equal(changes.special?.tone, 'amber');
  assert.equal(changes.special?.subBadge, 'Changes Requested');
  assert.equal(changes.special?.meta, 'ae/diff-9 → main');
  assert.equal(changes.special?.body, 'Add split view and line numbers.');

  const failed = parsePromptMessage(
    '[MetroDeck Code Review — Approval Execution Failed] "Fix auth" on branch \'ae/auth\' -> \'main\' was approved, but host execution failed:\n\nmerge conflict in auth.rs\n\nPlease resolve this issue on branch \'ae/auth\' and call submit_code_review again.'
  );
  assert.equal(failed.special?.kind, 'code_review');
  assert.equal(failed.special?.tone, 'rose');
  assert.equal(failed.special?.subBadge, 'Execution Failed');
  assert.equal(failed.special?.body, 'merge conflict in auth.rs');
});

test('parses inter-agent messages, Inbox Q&A answers, and access approvals', () => {
  const agentMsg = parsePromptMessage('[From Backend Worker (worker)]: API schema is ready on port 8420.');
  assert.equal(agentMsg.special?.kind, 'agent_message');
  assert.equal(agentMsg.special?.tone, 'violet');
  assert.equal(agentMsg.special?.title, 'Backend Worker');
  assert.equal(agentMsg.special?.subBadge, 'worker');
  assert.equal(agentMsg.special?.body, 'API schema is ready on port 8420.');
  assert.equal(formatPromptPreview('[From Backend Worker (worker)]: Ready').prefix, 'Backend Worker');

  const agentMsgWithId = parsePromptMessage(
    '[From DC Claude A (worker, id=acme-data-cente-1-cccd840b)]: Check router.\n\n[Reply via MetroDeck MCP `send_message` with target="acme-data-cente-1-cccd840b"]'
  );
  assert.equal(agentMsgWithId.special?.kind, 'agent_message');
  assert.equal(agentMsgWithId.special?.title, 'DC Claude A');
  assert.equal(agentMsgWithId.special?.subBadge, 'worker');
  assert.equal(agentMsgWithId.special?.meta, 'acme-data-cente-1-cccd840b');
  assert.equal(agentMsgWithId.special?.body, 'Check router.');

  const qa = parsePromptMessage('[User answered your question "Which database?"]: Postgres');
  assert.equal(qa.special?.kind, 'approval_answer');
  assert.equal(qa.special?.tone, 'cyan');
  assert.equal(qa.special?.title, 'Which database?');
  assert.equal(qa.special?.body, 'Postgres');

  const qaDeclined = parsePromptMessage('[User answered your question "Need token?"]: [User declined to answer] (skip it)');
  assert.equal(qaDeclined.special?.subBadge, 'Declined');
  assert.equal(qaDeclined.special?.body, 'skip it');

  const access = parsePromptMessage(
    "[MetroDeck Access Granted] Your request for mcp 'playwright' (scope: global, runtime: all) was APPROVED. You may proceed."
  );
  assert.equal(access.special?.kind, 'access_granted');
  assert.equal(access.special?.badge, 'Access Granted');

  const fleetAccess = parsePromptMessage(
    "[MetroDeck Operator Fleet Access Granted] Your request for catalog access to 'MetroDeck Operator Fleet catalog' (capability: compute.catalog) (session) was APPROVED. You may now proceed with operator_fleet_catalog / operator_fleet_run."
  );
  assert.equal(fleetAccess.special?.kind, 'access_granted');
  assert.equal(fleetAccess.special?.badge, 'Operator Fleet Access Granted');
  assert.equal(fleetAccess.special?.previewPrefix, 'Fleet');

  const legacyComputeAccess = parsePromptMessage(
    "[MetroDeck Compute Access Granted] Your request for catalog access was APPROVED."
  );
  assert.equal(legacyComputeAccess.special?.kind, 'access_granted');
  assert.equal(legacyComputeAccess.special?.badge, 'Compute Access Granted');
  assert.equal(legacyComputeAccess.special?.previewPrefix, 'Compute');
});

test('extracts prepended MetroDeck System Notice from real user prompts without polluting user bubble', () => {
  const combined =
    '[MetroDeck System Notice: Project Git Pipeline was switched to DIRECT mode (AE_GIT_PIPELINE_MODE=direct). Active branch: \'main\'.]\n\nPush this commit now';
  const parsed = parsePromptMessage(combined);
  assert.equal(parsed.special, null);
  assert.match(parsed.systemNotice ?? '', /DIRECT mode/);
  assert.equal(parsed.cleanText, 'Push this commit now');
  assert.equal(formatPromptPreview(combined).text, 'Push this commit now');
});

test('parses Autonomous /goal prompts and daemon restart recovery notices', () => {
  const goal = parsePromptMessage(
    '[Autonomous /goal mode activated]\nObjective: Ship v1.0\nCompletion criteria: All tests green\n\nWork thoroughly...'
  );
  assert.equal(goal.special?.kind, 'goal');
  assert.equal(goal.special?.title, 'Ship v1.0');
  assert.equal(goal.special?.subBadge, 'Started');

  const cont = parsePromptMessage(
    'Continue working toward your active /goal (iteration 3/25): Ship v1.0. Verify every deliverable with real evidence; include <!-- GOAL_COMPLETE --> once everything is verified complete.'
  );
  assert.equal(cont.special?.kind, 'goal');
  assert.equal(cont.special?.subBadge, 'Iteration 3/25');
  assert.equal(cont.special?.body, 'Ship v1.0.');

  const resumed = parsePromptMessage(
    '[System: MetroDeck daemon restarted while you were working on the previous request. Please continue.]\n\nFinish the refactor'
  );
  assert.equal(resumed.special?.kind, 'system');
  assert.equal(resumed.special?.badge, 'Auto-Resumed');
});

test('parses Inbox Q&A answers whose question title contains embedded double quotes', () => {
  const quoted = parsePromptMessage(
    '[User answered your question "You said "lets build for better anecdotes and such" — I want to make sure I build the right thin"]: Well all of it to be honest would be great.'
  );
  assert.equal(quoted.special?.kind, 'approval_answer');
  assert.equal(quoted.special?.badge, 'Inbox Answer');
  assert.equal(quoted.special?.subBadge, 'Answered');
  assert.equal(
    quoted.special?.title,
    'You said "lets build for better anecdotes and such" — I want to make sure I build the right thin'
  );
  assert.equal(quoted.special?.body, 'Well all of it to be honest would be great.');
});

test('parsePromptMessageSegments splits consecutive Inbox Q&A answers in one turn', () => {
  const combined = [
    '[User answered your question "Which stack?"]: Web + WebGPU\nNote: Keep desktop fallback',
    '',
    '[User answered your question "You said "anecdotes" — clarify?"]: Physically based lighting',
  ].join('\n');

  const segments = parsePromptMessageSegments(combined);
  assert.equal(segments.length, 2);
  assert.equal(segments[0].special?.kind, 'approval_answer');
  assert.equal(segments[0].special?.title, 'Which stack?');
  assert.equal(segments[0].special?.body, 'Web + WebGPU\nNote: Keep desktop fallback');
  assert.equal(segments[1].special?.kind, 'approval_answer');
  assert.equal(segments[1].special?.title, 'You said "anecdotes" — clarify?');
  assert.equal(segments[1].special?.body, 'Physically based lighting');
});

test('parsePromptMessageSegments splits a normal user message followed by an Inbox Q&A answer', () => {
  const combined = 'Quick follow-up\n\n[User answered your question "Run tests?"]: Unit tests, Build';
  const segments = parsePromptMessageSegments(combined);
  assert.equal(segments.length, 2);
  assert.equal(segments[0].special, null);
  assert.equal(segments[0].cleanText, 'Quick follow-up');
  assert.equal(segments[1].special?.kind, 'approval_answer');
  assert.equal(segments[1].special?.title, 'Run tests?');
  assert.equal(segments[1].special?.body, 'Unit tests, Build');
});

test('collapses Claude Code context compaction continuation summaries into a special panel', () => {
  const compacted = [
    'This session is being continued from a previous conversation that ran out of context. The summary below covers the earlier portion of the conversation.',
    '',
    '<system-reminder>',
    '<tools-used-before-summary>Agent, Bash, Edit, Read, Write</tools-used-before-summary>',
    '</system-reminder>',
    'Summary:',
    '## 1. Primary Request and Intent',
    '',
    'Building the distributed sync layer with one worker at a time.',
  ].join('\n');

  const parsed = parsePromptMessage(compacted);
  assert.equal(parsed.special?.kind, 'context_compaction');
  assert.equal(parsed.special?.tone, 'slate');
  assert.equal(parsed.special?.badge, 'Context Compacted');
  assert.equal(parsed.special?.subBadge, 'Continued');
  assert.equal(parsed.special?.title, 'Continued from previous conversation summary');
  assert.equal(parsed.special?.meta, '5 tools');
  assert.equal(parsed.special?.collapsible, true);
  assert.equal(parsed.special?.previewPrefix, 'Compacted');
  assert.ok(parsed.special?.body.startsWith('## 1. Primary Request and Intent'));
  assert.ok(!parsed.special?.body.includes('<system-reminder>'));
  assert.ok(!parsed.special?.body.includes('<tools-used-before-summary>'));

  const preview = formatPromptPreview(compacted);
  assert.equal(preview.isSpecial, true);
  assert.equal(preview.prefix, 'Compacted');
});

test('collapses <CONTEXT_SUMMARY> continuation blocks into a special panel', () => {
  const agyCompacted = [
    '<CONTEXT_SUMMARY>',
    'The following is a summary of the conversation history that has been truncated to fit within the context window:',
    '',
    '<summary>',
    '## Task Overview',
    'Finished migration and waiting on CI.',
    '</summary>',
    '</CONTEXT_SUMMARY>',
  ].join('\n');

  const parsed = parsePromptMessage(agyCompacted);
  assert.equal(parsed.special?.kind, 'context_compaction');
  assert.equal(parsed.special?.badge, 'Context Compacted');
  assert.equal(parsed.special?.subBadge, 'Summary');
  assert.equal(parsed.special?.collapsible, true);
  assert.ok(parsed.special?.body.startsWith('## Task Overview'));
  assert.ok(!parsed.special?.body.includes('<summary>'));
});

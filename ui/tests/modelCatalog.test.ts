import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  CUSTOM_MODEL_VALUE,
  CLAUDE_MODEL_OPTIONS,
  formatClaudeModelId,
  formatSessionModelBadge,
  parseStoredModelSelection,
  resolveAgyModelArg,
  resolveModelAndEffortForSubmission,
} from '../src/utils/modelCatalog.ts';

describe('modelCatalog', () => {
  it('resolves AGY base models and effort suffixes including Helium xhigh', () => {
    assert.equal(resolveAgyModelArg('gemini-4-neon', 'xhigh'), 'gemini-4-neon-xhigh');
    assert.equal(resolveAgyModelArg('gemini-helium', 'xhigh'), 'gemini-helium-xhigh');
    assert.equal(resolveAgyModelArg('gemini-4-carbon', 'xhigh'), 'gemini-4-carbon-high');
    assert.equal(resolveAgyModelArg('gemini-4-carbon', ''), 'gemini-4-carbon-medium');
    assert.equal(
      resolveAgyModelArg('gemini-pro-orchestrator-neon', 'high'),
      'gemini-pro-orchestrator-neon'
    );
    assert.equal(resolveAgyModelArg('claude-opus-5-5-high', 'low'), 'claude-opus-5-5-high');
  });

  it('parses stored AGY qualified model IDs back into preset + effort', () => {
    assert.deepEqual(parseStoredModelSelection('agy', 'gemini-4-neon-xhigh', null), {
      modelChoice: 'gemini-4-neon',
      customModel: '',
      effort: 'xhigh',
    });
    assert.deepEqual(parseStoredModelSelection('agy', 'gemini-helium-high', 'high'), {
      modelChoice: 'gemini-helium',
      customModel: '',
      effort: 'high',
    });
  });

  it('roundtrips custom model IDs cleanly for Claude, AGY, and Codex', () => {
    const sub = resolveModelAndEffortForSubmission(
      'codex',
      CUSTOM_MODEL_VALUE,
      'gpt-5.4-codex-preview',
      'high'
    );
    assert.deepEqual(sub, { model: 'gpt-5.4-codex-preview', effort: 'high' });

    const parsed = parseStoredModelSelection('codex', sub.model, sub.effort);
    assert.deepEqual(parsed, {
      modelChoice: CUSTOM_MODEL_VALUE,
      customModel: 'gpt-5.4-codex-preview',
      effort: 'high',
    });
  });

  it('formats crisp session model badges for composer and menu', () => {
    assert.equal(formatSessionModelBadge('claude', 'claude-opus-5-5', 'high'), 'Opus 5.5 · High');
    assert.equal(formatSessionModelBadge('agy', 'gemini-4-neon-xhigh', null), 'Neon · XHigh');
    assert.equal(formatSessionModelBadge('codex', 'gpt-5.4', 'medium'), 'GPT-5.4 · Medium');
    assert.equal(formatSessionModelBadge('claude', null, null), 'Default');
    assert.equal(formatSessionModelBadge('claude', null, 'max'), 'Default · Max');
  });

  it('lists current Claude models with explicit versions, not the 4.x generation', () => {
    const values = CLAUDE_MODEL_OPTIONS.map((o) => o.value);
    for (const id of ['claude-opus-5-6', 'claude-sonnet-5-6', 'claude-opus-5-5', 'claude-haiku-5-5', 'claude-fable-5-2']) {
      assert.ok(values.includes(id), id);
    }
    assert.ok(!values.some((v) => /-4-\d/.test(v)), 'no Claude 4.x presets');
  });

  it('labels reported model IDs with an explicit major.minor version', () => {
    assert.equal(formatClaudeModelId('claude-opus-5-5'), 'Opus 5.5');
    assert.equal(formatClaudeModelId('claude-opus-5'), 'Opus 5.0');
    assert.equal(formatClaudeModelId('claude-sonnet-4-5-20250929'), 'Sonnet 4.5');
    assert.equal(formatClaudeModelId('claude-fable-5-2[1m]'), 'Fable 5.2 · 1M');
    assert.equal(formatClaudeModelId('gpt-5.4'), null);
  });

  it('shows the version a session actually runs when an alias or the default is selected', () => {
    assert.equal(formatSessionModelBadge('claude', 'opus', null, 'claude-opus-5'), 'Opus 5.0');
    assert.equal(formatSessionModelBadge('claude', 'opus[1m]', 'high', 'claude-opus-5-5'), 'Opus 5.5 · High');
    assert.equal(formatSessionModelBadge('claude', null, null, 'claude-opus-5-5'), 'Opus 5.5');
    // An explicit pick is shown as picked; without a reported model, the alias stays as is.
    assert.equal(formatSessionModelBadge('claude', 'claude-sonnet-5-5', null, 'claude-opus-5'), 'Sonnet 5.5');
    assert.equal(formatSessionModelBadge('claude', 'opus', null), 'Opus');
    // Custom Claude IDs get the same explicit version label.
    assert.equal(formatSessionModelBadge('claude', 'claude-opus-5', null), 'Opus 5.0');
  });
});

import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import {
  CUSTOM_MODEL_VALUE,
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
    assert.equal(formatSessionModelBadge('claude', 'claude-opus-4-6', 'high'), 'Opus 4.6 · High');
    assert.equal(formatSessionModelBadge('agy', 'gemini-4-neon-xhigh', null), 'Neon · XHigh');
    assert.equal(formatSessionModelBadge('codex', 'gpt-5.4', 'medium'), 'GPT-5.4 · Medium');
    assert.equal(formatSessionModelBadge('claude', null, null), 'Default');
    assert.equal(formatSessionModelBadge('claude', null, 'max'), 'Default · Max');
  });
});

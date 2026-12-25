export type ModelRuntimeKey = 'claude' | 'agy' | 'codex';

export interface ModelSelectOption {
  value: string;
  label: string;
  shortLabel?: string;
}

export const CUSTOM_MODEL_VALUE = '__custom__';

export const CLAUDE_MODEL_OPTIONS: ModelSelectOption[] = [
  { value: '', label: 'Default' },
  { value: 'claude-opus-5-6', label: 'Opus 5.6', shortLabel: 'Opus 5.6' },
  { value: 'claude-sonnet-5-6', label: 'Sonnet 5.6', shortLabel: 'Sonnet 5.6' },
  { value: 'claude-opus-5-5', label: 'Opus 5.5', shortLabel: 'Opus 5.5' },
  { value: 'claude-sonnet-5-5', label: 'Sonnet 5.5', shortLabel: 'Sonnet 5.5' },
  { value: 'claude-haiku-5-5', label: 'Haiku 5.5', shortLabel: 'Haiku 5.5' },
  { value: 'claude-fable-5-2', label: 'Fable 5.2', shortLabel: 'Fable 5.2' },
  // Aliases: the installed Claude Code CLI decides which version these mean, so the badge shows
  // the version a session actually ran (from its transcript) whenever one of these is selected.
  { value: 'opus', label: 'Opus (latest)', shortLabel: 'Opus' },
  { value: 'sonnet', label: 'Sonnet (latest)', shortLabel: 'Sonnet' },
  { value: 'haiku', label: 'Haiku (latest)', shortLabel: 'Haiku' },
  { value: 'fable', label: 'Fable (latest)', shortLabel: 'Fable' },
  { value: CUSTOM_MODEL_VALUE, label: 'Custom model ID…' },
];

export const CLAUDE_EFFORT_OPTIONS: ModelSelectOption[] = [
  { value: '', label: 'Default' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'max', label: 'Max' },
];

export const AGY_MODEL_OPTIONS: ModelSelectOption[] = [
  { value: '', label: 'Default' },
  { value: 'gemini-4-neon', label: 'Gemini Neon', shortLabel: 'Neon' },
  { value: 'gemini-4-carbon', label: 'Gemini Carbon', shortLabel: 'Carbon' },
  { value: 'gemini-helium', label: 'Gemini Helium', shortLabel: 'Helium' },
  { value: 'gemini-4-hydrogen', label: 'Gemini Hydrogen', shortLabel: 'Hydrogen' },
  { value: 'gemini-pro-orchestrator-neon', label: 'Orchestrator (Neon)', shortLabel: 'Orch Neon' },
  { value: 'gemini-pro-orchestrator', label: 'Orchestrator (Carbon)', shortLabel: 'Orch Carbon' },
  { value: 'claude-opus-5-5', label: 'Claude Opus 5.5', shortLabel: 'Opus 5.5' },
  { value: 'claude-sonnet-5-5', label: 'Claude Sonnet 5.5', shortLabel: 'Sonnet 5.5' },
  { value: CUSTOM_MODEL_VALUE, label: 'Custom model ID…' },
];

export const AGY_EFFORT_OPTIONS: ModelSelectOption[] = [
  { value: '', label: 'Default' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'xhigh', label: 'XHigh' },
  { value: 'max', label: 'Max' },
];

export const CODEX_MODEL_OPTIONS: ModelSelectOption[] = [
  { value: '', label: 'Default' },
  { value: 'gpt-5.4', label: 'GPT-5.4', shortLabel: 'GPT-5.4' },
  { value: 'gpt-5.3-codex', label: 'GPT-5.3 Codex', shortLabel: 'GPT-5.3' },
  { value: 'gpt-5.2-codex', label: 'GPT-5.2 Codex', shortLabel: 'GPT-5.2' },
  { value: 'o3', label: 'o3', shortLabel: 'o3' },
  { value: 'o4-mini', label: 'o4-mini', shortLabel: 'o4-mini' },
  { value: CUSTOM_MODEL_VALUE, label: 'Custom model ID…' },
];

export const CODEX_EFFORT_OPTIONS: ModelSelectOption[] = [
  { value: '', label: 'Default' },
  { value: 'low', label: 'Low' },
  { value: 'medium', label: 'Medium' },
  { value: 'high', label: 'High' },
  { value: 'xhigh', label: 'XHigh' },
];

const AGY_XHIGH_BASES = new Set(['gemini-4-neon', 'gemini-helium', 'gemini-4-hydrogen']);

export function normalizeModelRuntimeKey(runtime: unknown): ModelRuntimeKey | null {
  if (typeof runtime === 'string') {
    const k = runtime.trim().toLowerCase();
    if (k === 'claude' || k === 'agy' || k === 'codex') return k;
  }
  return null;
}

export function getModelOptionsForRuntime(runtime: ModelRuntimeKey): ModelSelectOption[] {
  if (runtime === 'claude') return CLAUDE_MODEL_OPTIONS;
  if (runtime === 'agy') return AGY_MODEL_OPTIONS;
  return CODEX_MODEL_OPTIONS;
}

export function getEffortOptionsForRuntime(runtime: ModelRuntimeKey): ModelSelectOption[] {
  if (runtime === 'claude') return CLAUDE_EFFORT_OPTIONS;
  if (runtime === 'agy') return AGY_EFFORT_OPTIONS;
  return CODEX_EFFORT_OPTIONS;
}

export function resolveAgyModelArg(baseModel: string, effort: string): string | null {
  const m = baseModel.trim();
  if (!m) return null;
  if (
    m.startsWith('gemini-pro-orchestrator') ||
    m.endsWith('-low') ||
    m.endsWith('-medium') ||
    m.endsWith('-high') ||
    m.endsWith('-xhigh')
  ) {
    return m;
  }
  const hasXhigh = AGY_XHIGH_BASES.has(m);
  const eff = effort.trim().toLowerCase();
  if (eff === 'low' || eff === 'medium' || eff === 'high') {
    return `${m}-${eff}`;
  }
  if (eff === 'xhigh' || eff === 'max') {
    return `${m}-${hasXhigh ? 'xhigh' : 'high'}`;
  }
  return `${m}-medium`;
}

export function resolveModelAndEffortForSubmission(
  runtime: ModelRuntimeKey,
  modelChoice: string,
  customModel: string,
  effort: string
): { model: string | null; effort: string | null } {
  const cleanEffort = effort.trim() || null;
  if (modelChoice === CUSTOM_MODEL_VALUE) {
    const custom = customModel.trim() || null;
    return { model: custom, effort: cleanEffort };
  }
  const base = modelChoice.trim();
  if (!base) {
    return { model: null, effort: cleanEffort };
  }
  if (runtime === 'agy') {
    return {
      model: resolveAgyModelArg(base, effort),
      effort: cleanEffort,
    };
  }
  return {
    model: base,
    effort: cleanEffort,
  };
}

export function parseStoredModelSelection(
  runtime: ModelRuntimeKey,
  storedModel: string | null | undefined,
  storedEffort: string | null | undefined
): { modelChoice: string; customModel: string; effort: string } {
  const rawModel = (storedModel ?? '').trim();
  const rawEffort = (storedEffort ?? '').trim().toLowerCase();
  const options = getModelOptionsForRuntime(runtime);
  const presetValues = new Set(
    options.filter((o) => o.value && o.value !== CUSTOM_MODEL_VALUE).map((o) => o.value)
  );

  if (!rawModel) {
    return { modelChoice: '', customModel: '', effort: rawEffort };
  }

  if (presetValues.has(rawModel)) {
    return { modelChoice: rawModel, customModel: '', effort: rawEffort };
  }

  // AGY encodes effort suffixes onto base model IDs (e.g. `gemini-4-neon-xhigh`).
  if (runtime === 'agy') {
    const m = rawModel.match(/^(.*)-(low|medium|high|xhigh)$/);
    if (m && presetValues.has(m[1])) {
      return {
        modelChoice: m[1],
        customModel: '',
        effort: rawEffort || m[2],
      };
    }
  }

  return {
    modelChoice: CUSTOM_MODEL_VALUE,
    customModel: rawModel,
    effort: rawEffort,
  };
}

const CLAUDE_FAMILY_ALIASES = new Set(['opus', 'sonnet', 'haiku', 'fable']);

/**
 * Human label with an explicit version for a concrete Claude model ID the agent reported, e.g.
 * `claude-opus-5-5` → `Opus 5.5`, `claude-opus-5` → `Opus 5.0` (so it can't be mistaken for 5.5),
 * `claude-sonnet-4-5-20250929` → `Sonnet 4.5`. Returns null for anything else.
 */
export function formatClaudeModelId(modelId: string | null | undefined): string | null {
  const raw = (modelId ?? '').trim().toLowerCase();
  const m = raw.match(/^(?:anthropic\/)?claude-(opus|sonnet|haiku|fable)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?(\[1m\])?$/);
  if (!m) return null;
  const family = m[1].charAt(0).toUpperCase() + m[1].slice(1);
  const version = `${m[2]}.${m[3] ?? '0'}`;
  return `${family} ${version}${m[4] ? ' · 1M' : ''}`;
}

function isAliasOrDefaultModel(rawModel: string): boolean {
  const base = rawModel.trim().toLowerCase().replace(/\[1m\]$/, '');
  return !base || CLAUDE_FAMILY_ALIASES.has(base);
}

function formatEffortLabel(effort: string): string {
  const e = effort.trim().toLowerCase();
  if (!e) return '';
  if (e === 'xhigh') return 'XHigh';
  return e.charAt(0).toUpperCase() + e.slice(1);
}

export function formatSessionModelBadge(
  runtime: unknown,
  storedModel: string | null | undefined,
  storedEffort: string | null | undefined,
  /** The model the session's newest assistant reply reports, when known (from its transcript). */
  reportedModel?: string | null
): string {
  const rk = normalizeModelRuntimeKey(runtime);
  const rawModel = (storedModel ?? '').trim();
  const rawEffort = (storedEffort ?? '').trim();

  if (!rk) {
    return rawModel || 'Default';
  }

  // A default or alias selection ("Opus (latest)") says nothing about the version; the installed
  // CLI picks it. Show what the session actually ran instead, with its explicit version.
  const reportedLabel = rk === 'claude' ? formatClaudeModelId(reportedModel) : null;
  if (reportedLabel && isAliasOrDefaultModel(rawModel)) {
    const effortLabel = formatEffortLabel(rawEffort);
    return effortLabel ? `${reportedLabel} · ${effortLabel}` : reportedLabel;
  }

  const parsed = parseStoredModelSelection(rk, rawModel, rawEffort);
  const options = getModelOptionsForRuntime(rk);

  let modelLabel = '';
  if (parsed.modelChoice === CUSTOM_MODEL_VALUE) {
    modelLabel = (rk === 'claude' && formatClaudeModelId(parsed.customModel)) || parsed.customModel;
  } else if (parsed.modelChoice) {
    const hit = options.find((o) => o.value === parsed.modelChoice);
    modelLabel = hit?.shortLabel || hit?.label || parsed.modelChoice;
  }

  const effortLabel = formatEffortLabel(parsed.effort);
  if (modelLabel && effortLabel) return `${modelLabel} · ${effortLabel}`;
  if (modelLabel) return modelLabel;
  if (effortLabel) return `Default · ${effortLabel}`;
  return 'Default';
}

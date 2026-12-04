export interface ParsedHotkey {
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
  key: string; // canonical key token: e.g. 'Space', 'V', 'F9', 'Backquote'
}

const MODIFIER_KEYS = new Set(['Control', 'Alt', 'AltGraph', 'Shift', 'Meta', 'OS']);

export function normalizeEventKey(e: KeyboardEvent): string | null {
  if (MODIFIER_KEYS.has(e.key)) return null;

  if (e.code === 'Space' || e.key === ' ' || e.key === 'Spacebar' || e.key === '\u00a0') {
    return 'Space';
  }
  if (e.code === 'Backquote' || e.key === '`') return 'Backquote';
  if (e.code.startsWith('Key') && e.code.length === 4) {
    return e.code.slice(3).toUpperCase();
  }
  if (e.code.startsWith('Digit') && e.code.length === 6) {
    return e.code.slice(5);
  }
  if (/^F([1-9]|1[0-2])$/i.test(e.key)) {
    return e.key.toUpperCase();
  }
  if (e.key.length === 1) {
    return e.key.toUpperCase();
  }
  return e.key;
}

export function parseHotkey(spec: string): ParsedHotkey | null {
  const parts = spec
    .split('+')
    .map((p) => p.trim())
    .filter(Boolean);
  if (parts.length === 0) return null;

  const parsed: ParsedHotkey = {
    ctrl: false,
    alt: false,
    shift: false,
    meta: false,
    key: '',
  };

  for (const raw of parts) {
    const lower = raw.toLowerCase();
    if (lower === 'ctrl' || lower === 'control') {
      parsed.ctrl = true;
    } else if (lower === 'alt' || lower === 'option') {
      parsed.alt = true;
    } else if (lower === 'shift') {
      parsed.shift = true;
    } else if (lower === 'meta' || lower === 'cmd' || lower === 'win' || lower === 'super') {
      parsed.meta = true;
    } else if (lower === 'space') {
      parsed.key = 'Space';
    } else if (lower === '`' || lower === 'backquote') {
      parsed.key = 'Backquote';
    } else if (raw.length === 1) {
      parsed.key = raw.toUpperCase();
    } else {
      parsed.key = raw;
    }
  }

  return parsed.key ? parsed : null;
}

export function eventToHotkeyString(e: KeyboardEvent): string | null {
  const key = normalizeEventKey(e);
  if (!key) return null;

  const tokens: string[] = [];
  if (e.ctrlKey) tokens.push('Ctrl');
  if (e.altKey) tokens.push('Alt');
  if (e.shiftKey) tokens.push('Shift');
  if (e.metaKey) tokens.push('Meta');
  tokens.push(key);
  return tokens.join('+');
}

export function matchesHotkeyDown(e: KeyboardEvent, spec: string): boolean {
  const target = parseHotkey(spec);
  if (!target) return false;

  if (
    e.ctrlKey !== target.ctrl ||
    e.altKey !== target.alt ||
    e.shiftKey !== target.shift ||
    e.metaKey !== target.meta
  ) {
    return false;
  }

  const key = normalizeEventKey(e);
  return key !== null && key.toLowerCase() === target.key.toLowerCase();
}

/**
 * Returns true if releasing this key ends a held hotkey combo (either the
 * primary key or any required modifier was released).
 */
export function matchesHotkeyUp(e: KeyboardEvent, spec: string): boolean {
  const target = parseHotkey(spec);
  if (!target) return false;

  if (target.ctrl && e.key === 'Control') return true;
  if (target.alt && (e.key === 'Alt' || e.key === 'AltGraph')) return true;
  if (target.shift && e.key === 'Shift') return true;
  if (target.meta && (e.key === 'Meta' || e.key === 'OS')) return true;

  const key = normalizeEventKey(e);
  return key !== null && key.toLowerCase() === target.key.toLowerCase();
}

export function formatHotkeyLabel(spec: string): string {
  return spec.replace(/\bBackquote\b/gi, '`');
}

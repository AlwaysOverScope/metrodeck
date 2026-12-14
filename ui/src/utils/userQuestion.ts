export function isMultiSelectQuestion(
  preview: Record<string, unknown> | null | undefined
): boolean {
  if (!preview || typeof preview !== 'object') return false;
  if (
    preview.multi_select === true ||
    preview.is_multi_select === true ||
    preview.allow_multiple === true
  ) {
    return true;
  }
  const rt =
    typeof preview.response_type === 'string' ? preview.response_type.trim().toLowerCase() : '';
  return rt === 'multi' || rt === 'multi_select' || rt === 'multiple' || rt === 'checkbox';
}

export function toggleQuestionSelection(selected: readonly string[], value: string): string[] {
  const idx = selected.indexOf(value);
  if (idx >= 0) {
    return [...selected.slice(0, idx), ...selected.slice(idx + 1)];
  }
  return [...selected, value];
}

export interface UserQuestionSubmitPayload {
  answer: string;
  selectedOptions: string[];
}

export function buildUserQuestionPayload(input: {
  multiSelect: boolean;
  selectedOptions?: readonly string[];
  freeText?: string;
}): UserQuestionSubmitPayload | null {
  const note = (input.freeText ?? '').trim();
  const seen = new Set<string>();
  const picked: string[] = [];
  for (const raw of input.selectedOptions ?? []) {
    const trimmed = raw.trim();
    if (!trimmed || seen.has(trimmed)) continue;
    seen.add(trimmed);
    picked.push(trimmed);
  }

  if (!input.multiSelect) {
    const answer = note || picked[0] || '';
    if (!answer) return null;
    return { answer, selectedOptions: picked.length > 0 ? [picked[0]] : [] };
  }

  if (picked.length === 0 && !note) return null;
  if (picked.length === 0) {
    return { answer: note, selectedOptions: [] };
  }
  const joined = picked.join(', ');
  const answer = note ? `${joined}\nNote: ${note}` : joined;
  return { answer, selectedOptions: picked };
}

/**
 * Crisp monoline hover-reveal Copy button injected inside `.md-code-wrap` containers.
 * Styled in `src/styles/global.css` using Obsidian Glass / Porcelain Crisp design tokens.
 */
export const CODE_BLOCK_COPY_BTN_HTML =
  '<button type="button" class="md-code-copy-btn" aria-label="Copy code" title="Copy code">' +
  '<svg class="md-code-copy-btn__icon md-code-copy-btn__icon--copy" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
  '<rect x="9" y="9" width="13" height="13" rx="2" ry="2"></rect>' +
  '<path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"></path>' +
  '</svg>' +
  '<svg class="md-code-copy-btn__icon md-code-copy-btn__icon--check" viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">' +
  '<polyline points="20 6 9 17 4 12"></polyline>' +
  '</svg>' +
  '<span class="md-code-copy-btn__label">Copy</span>' +
  '</button>';

const copiedTimers = new WeakMap<HTMLButtonElement, number>();

export async function copyCodeBlockText(text: string): Promise<boolean> {
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to execCommand fallback (e.g. non-HTTPS LAN sessions)
    }
  }
  if (typeof document === 'undefined' || !document.body) return false;
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.setAttribute('readonly', '');
  ta.style.position = 'fixed';
  ta.style.top = '-9999px';
  ta.style.left = '-9999px';
  ta.style.opacity = '0';
  document.body.appendChild(ta);
  try {
    ta.focus();
    ta.select();
    return document.execCommand('copy');
  } catch {
    return false;
  } finally {
    document.body.removeChild(ta);
  }
}

function flashCopiedState(btn: HTMLButtonElement) {
  const prev = copiedTimers.get(btn);
  if (prev !== undefined) {
    window.clearTimeout(prev);
  }
  btn.classList.add('md-code-copy-btn--copied');
  btn.setAttribute('aria-label', 'Copied');
  btn.title = 'Copied';
  const label = btn.querySelector('.md-code-copy-btn__label');
  if (label) label.textContent = 'Copied';

  const timer = window.setTimeout(() => {
    btn.classList.remove('md-code-copy-btn--copied');
    btn.setAttribute('aria-label', 'Copy code');
    btn.title = 'Copy code';
    const lbl = btn.querySelector('.md-code-copy-btn__label');
    if (lbl) lbl.textContent = 'Copy';
    copiedTimers.delete(btn);
  }, 1600);
  copiedTimers.set(btn, timer);
}

/**
 * Handle delegated clicks on `.md-code-copy-btn`. Returns `true` if a code block copy button
 * was clicked and handled.
 */
export function handleCodeBlockCopyClick(
  ev: MouseEvent,
  onCopied?: () => void
): boolean {
  if (ev.defaultPrevented) return false;
  const target = ev.target as HTMLElement | null;
  const btn = target?.closest?.('button.md-code-copy-btn') as HTMLButtonElement | null;
  if (!btn) return false;

  ev.preventDefault();
  ev.stopPropagation();

  const wrap = btn.closest('.md-code-wrap');
  const codeEl = wrap?.querySelector('pre code') ?? wrap?.querySelector('pre');
  const text = codeEl?.textContent ?? '';
  void copyCodeBlockText(text).then((ok) => {
    if (ok) {
      flashCopiedState(btn);
      onCopied?.();
    }
  });
  return true;
}

let listenerInstalled = false;

/**
 * Install a single document-level click listener so `.md-code-copy-btn` works inside every
 * rendered markdown container (`AeMarkdown`, `ProjectInfoView`, `ProjectsView`, etc.).
 */
export function installCodeBlockCopyListener(onCopied?: () => void) {
  if (listenerInstalled || typeof document === 'undefined') return;
  listenerInstalled = true;
  document.addEventListener('click', (ev) => {
    handleCodeBlockCopyClick(ev, onCopied);
  });
}

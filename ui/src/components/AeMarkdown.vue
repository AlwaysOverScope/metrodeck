<script lang="ts">
// Single shared rAF-coalesced window resize listener for markdown messages that actually contain
// tables. Avoids mounting N global `window.resize` listeners across a long chat transcript.
const tableResizeCallbacks = new Set<() => void>();
let tableResizeRafId: number | null = null;
let tableResizeAttached = false;

function onSharedTableWindowResize() {
  if (tableResizeRafId !== null) return;
  tableResizeRafId = requestAnimationFrame(() => {
    tableResizeRafId = null;
    for (const cb of tableResizeCallbacks) {
      cb();
    }
  });
}

function subscribeTableResize(cb: () => void) {
  tableResizeCallbacks.add(cb);
  if (!tableResizeAttached && typeof window !== 'undefined') {
    window.addEventListener('resize', onSharedTableWindowResize, { passive: true });
    tableResizeAttached = true;
  }
}

function unsubscribeTableResize(cb: () => void) {
  tableResizeCallbacks.delete(cb);
  if (tableResizeAttached && tableResizeCallbacks.size === 0 && typeof window !== 'undefined') {
    window.removeEventListener('resize', onSharedTableWindowResize);
    tableResizeAttached = false;
    if (tableResizeRafId !== null) {
      cancelAnimationFrame(tableResizeRafId);
      tableResizeRafId = null;
    }
  }
}
</script>

<script setup lang="ts">
import { computed, nextTick, onMounted, onUnmounted, ref, watch } from 'vue';
import AeMermaidBlock from '@/components/AeMermaidBlock.vue';
import { isAndroidNativeApp, openAuthBrowser, triggerHaptic } from '@/services/androidBridge';
import { openEditorUri } from '@/services/tauriBridge';
import { useAppStore } from '@/stores/app';
import { useSettingsStore } from '@/stores/settings';
import {
  AGENT_ID_CLASS,
  AGENT_ID_RESOLVED_CLASS,
  agentIdFromElement,
  markAgentIdCandidates,
} from '@/utils/agentIdRefs';
import {
  buildEditorFileUri,
  fileChipActionTooltip,
  getFileOpenEditorMeta,
  resolveRemoteSshTargetForServer,
} from '@/utils/editorLinks';
import {
  CODE_BLOCK_COPY_BTN_HTML,
  handleCodeBlockCopyClick,
} from '@/utils/codeBlockCopy';
import { splitAutolinkUrl } from '@/utils/markdownLink';
import { splitMarkdownWithMermaidSegments } from '@/utils/mermaidRenderer';

const props = defineProps<{
  text: string;
}>();

const app = useAppStore();
const settings = useSettingsStore();
const rootEl = ref<HTMLElement | null>(null);
const isAndroid = isAndroidNativeApp();

function isNarrowOrAndroidViewport(): boolean {
  if (isAndroid) return true;
  if (typeof window === 'undefined') return false;
  return window.innerWidth <= 820;
}

function updateTableOverflowFlags() {
  if (!hasTableBlocks.value) return;
  // `.md-table-bar` is hidden on desktop (>820px and non-Android), so skip forced layout reads there.
  if (!isNarrowOrAndroidViewport()) return;
  const el = rootEl.value;
  if (!el) return;
  const blocks = el.querySelectorAll<HTMLElement>('.md-table-block');
  if (blocks.length === 0) return;
  // Two-pass read-then-write avoids read/write layout thrashing across multiple tables.
  const pendingWrites: Array<{ block: HTMLElement; overflows: boolean }> = [];
  for (const block of blocks) {
    if (block.classList.contains('md-table-block--fit')) {
      pendingWrites.push({ block, overflows: true });
      continue;
    }
    const wrap = block.querySelector<HTMLElement>('.md-table-wrap');
    if (!wrap) continue;
    pendingWrites.push({ block, overflows: wrap.scrollWidth > wrap.clientWidth + 4 });
  }
  for (const { block, overflows } of pendingWrites) {
    if (block.classList.contains('md-table-block--overflowing') !== overflows) {
      block.classList.toggle('md-table-block--overflowing', overflows);
    }
  }
}

let resizeObs: ResizeObserver | null = null;
let lastObservedTableWidth = -1;
let isMounted = false;

function handleSharedTableResize() {
  syncTableOverflowObservers();
  updateTableOverflowFlags();
}

function syncTableOverflowObservers() {
  if (!isMounted) return;
  if (!hasTableBlocks.value) {
    resizeObs?.disconnect();
    resizeObs = null;
    lastObservedTableWidth = -1;
    unsubscribeTableResize(handleSharedTableResize);
    return;
  }
  subscribeTableResize(handleSharedTableResize);
  // Only attach a ResizeObserver on narrow/Android viewports where `.md-table-bar` is visible,
  // and react only to real non-zero width changes so `content-visibility: auto` reveals during
  // vertical scroll never trigger forced-layout table measurements.
  if (isNarrowOrAndroidViewport() && typeof ResizeObserver !== 'undefined' && rootEl.value) {
    if (!resizeObs) {
      resizeObs = new ResizeObserver((entries) => {
        const width = Math.round(entries[0]?.contentRect?.width ?? 0);
        if (width <= 0 || width === lastObservedTableWidth) return;
        lastObservedTableWidth = width;
        updateTableOverflowFlags();
      });
      resizeObs.observe(rootEl.value);
    }
  } else if (resizeObs) {
    resizeObs.disconnect();
    resizeObs = null;
    lastObservedTableWidth = -1;
  }
}

onMounted(() => {
  isMounted = true;
  if (hasTableBlocks.value) {
    syncTableOverflowObservers();
    void nextTick(updateTableOverflowFlags);
  }
});

onUnmounted(() => {
  isMounted = false;
  resizeObs?.disconnect();
  resizeObs = null;
  lastObservedTableWidth = -1;
  unsubscribeTableResize(handleSharedTableResize);
});

function flashFileChipState(fileChip: HTMLButtonElement, cls: 'md-file-chip--copied' | 'md-file-chip--opened') {
  fileChip.classList.remove('md-file-chip--copied', 'md-file-chip--opened');
  fileChip.classList.add(cls);
  window.setTimeout(() => fileChip.classList.remove(cls), 1200);
}

function copyFilePathToClipboard(fileChip: HTMLButtonElement, filePath: string) {
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    void navigator.clipboard
      .writeText(filePath)
      .then(() => {
        flashFileChipState(fileChip, 'md-file-chip--copied');
      })
      .catch(() => {});
  }
}

function handleMarkdownMouseOver(ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  const fileChip = target?.closest?.('button.md-file-chip') as HTMLButtonElement | null;
  if (!fileChip) return;
  const filePath = fileChip.getAttribute('data-file-path')?.trim();
  if (!filePath) return;
  const effectiveEditor = isAndroid ? 'copy-path' : settings.fileOpenEditor;
  const tooltip = fileChipActionTooltip(effectiveEditor, filePath);
  if (fileChip.title !== tooltip) {
    fileChip.title = tooltip;
  }
}

function handleMarkdownClick(ev: MouseEvent) {
  if (
    handleCodeBlockCopyClick(ev, () => {
      if (isAndroid) triggerHaptic('tick');
    })
  ) {
    return;
  }
  const target = ev.target as HTMLElement | null;
  const fitBtn = target?.closest?.('button.md-table-fit-btn') as HTMLButtonElement | null;
  if (fitBtn) {
    ev.preventDefault();
    const block = fitBtn.closest('.md-table-block');
    if (block) {
      const nextFit = !block.classList.contains('md-table-block--fit');
      block.classList.toggle('md-table-block--fit', nextFit);
      fitBtn.textContent = nextFit ? 'Scroll view' : 'Fit screen';
      fitBtn.setAttribute('aria-pressed', String(nextFit));
      if (isAndroid) triggerHaptic('tick');
      if (!nextFit) {
        void nextTick(updateTableOverflowFlags);
      }
    }
    return;
  }

  const fileChip = target?.closest?.('button.md-file-chip') as HTMLButtonElement | null;
  if (fileChip) {
    ev.preventDefault();
    const filePath = fileChip.getAttribute('data-file-path')?.trim();
    if (!filePath) return;

    const editorId = settings.fileOpenEditor;
    if (isAndroid || editorId === 'copy-path' || ev.altKey) {
      copyFilePathToClipboard(fileChip, filePath);
      if (isAndroid) triggerHaptic('tick');
      return;
    }

    const remoteSshHost = resolveRemoteSshTargetForServer(settings.serverUrl, app.managedInfras);
    const editorUri = buildEditorFileUri(editorId, filePath, { remoteSshHost });
    if (!editorUri) {
      copyFilePathToClipboard(fileChip, filePath);
      return;
    }

    const editorName = getFileOpenEditorMeta(editorId).name;
    void openEditorUri(editorUri)
      .then((opened) => {
        if (opened) {
          flashFileChipState(fileChip, 'md-file-chip--opened');
        } else {
          copyFilePathToClipboard(fileChip, filePath);
          app.addToast(
            'warning',
            `Could not open in ${editorName}`,
            'Copied file path to clipboard instead.'
          );
        }
      })
      .catch(() => {
        copyFilePathToClipboard(fileChip, filePath);
        app.addToast(
          'warning',
          `Could not open in ${editorName}`,
          'Copied file path to clipboard instead.'
        );
      });
    return;
  }

  const anchor = target?.closest?.('a.md-link') as HTMLAnchorElement | null;
  if (!anchor) return;
  const href = anchor.getAttribute('href')?.trim();
  if (!href || !/^https?:\/\//i.test(href)) return;
  if (isAndroid) {
    ev.preventDefault();
    openAuthBrowser(href);
  }
}

function escapeHtml(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

function applyEmphasis(s: string): string {
  let out = s;
  // Bold
  out = out.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  // Strikethrough
  out = out.replace(/~~([^~]+)~~/g, '<del>$1</del>');
  // Italic
  out = out.replace(/(^|[^*])\*([^*]+)\*/g, '$1<em>$2</em>');
  return out;
}

function restorePlaceholdersOutsideTags(
  html: string,
  pattern: RegExp,
  lookup: (idx: number) => string
): string {
  return html
    .split(/(<[^>]*>)/g)
    .map((part, i) =>
      i % 2 === 1 ? part : part.replace(pattern, (_m, idx: string) => lookup(Number(idx)))
    )
    .join('');
}

function renderInline(line: string): string {
  // Strip NUL bytes before placeholder substitution so user input can never forge sentinels.
  const sanitized = line.replace(/\u0000/g, '');
  const codeSpans: string[] = [];
  // Extract inline code spans BEFORE formatting regexes so `*`, `~`, URLs, or `[...]` inside code stay intact.
  let out = escapeHtml(sanitized).replace(/`([^`]+)`/g, (_m, code: string) => {
    const idx = codeSpans.push(`<code class="md-inline-code">${code}</code>`) - 1;
    return `\u0000CODE${idx}\u0000`;
  });

  // Markdown file:// links [label](file:///path/to/file#L10-L20) -> clean compact file chip
  // Exclude NUL sentinels and reject UNC (`file:////...`) or path traversal (`..` / `.`) targets.
  out = out.replace(
    /\[([^\]]+)\]\((file:\/\/\/[^)\s\u0000]+)\)/g,
    (_m, rawLabel: string, rawHref: string) => {
      const pathPart = rawHref.replace(/^file:\/\//i, '');
      const hashIdx = pathPart.indexOf('#');
      const cleanPath = hashIdx >= 0 ? pathPart.slice(0, hashIdx) : pathPart;
      if (
        cleanPath.startsWith('//') ||
        cleanPath.includes('\\') ||
        cleanPath.split('/').some((seg) => seg === '.' || seg === '..' || /^%2e(?:%2e)?$/i.test(seg))
      ) {
        return applyEmphasis(rawLabel);
      }
      const hash = hashIdx >= 0 ? pathPart.slice(hashIdx + 1) : '';
      const lineMatch = hash.match(/^L(\d+)(?:-L?(\d+))?$/i);
      const lineSuffix = lineMatch
        ? lineMatch[2]
          ? `:${lineMatch[1]}–${lineMatch[2]}`
          : `:${lineMatch[1]}`
        : '';
      const alreadyHasLine = /:\d+/.test(rawLabel);
      const displayLabel = applyEmphasis(rawLabel);
      const lineHtml =
        lineSuffix && !alreadyHasLine
          ? `<span class="md-file-chip__lines">${lineSuffix}</span>`
          : '';
      const copyText = lineMatch ? `${cleanPath}:${lineMatch[1]}` : cleanPath;
      return `<button type="button" class="md-file-chip" data-file-path="${copyText}" title="${pathPart}">${displayLabel}${lineHtml}</button>`;
    }
  );

  // Markdown links [label](https://...) — exclude NUL sentinels from href URLs.
  out = out.replace(
    /\[([^\]]+)\]\((https?:\/\/[^)\s\u0000]+)\)/g,
    (_m, label: string, href: string) =>
      `<a class="md-link" href="${href}" target="_blank" rel="noopener noreferrer">${applyEmphasis(label)}</a>`
  );

  // Protect existing <a ...>...</a> and <button class="md-file-chip"...>...</button> tags before autolinking/emphasis
  const protectedLinks: string[] = [];
  out = out.replace(
    /<a\b[^>]*>[\s\S]*?<\/a>|<button\b[^>]*class="md-file-chip"[^>]*>[\s\S]*?<\/button>/g,
    (tag) => {
      const idx = protectedLinks.push(tag) - 1;
      return `\u0000LINK${idx}\u0000`;
    }
  );

  // Autolink bare http(s):// URLs while trimming trailing punctuation, markdown emphasis delimiters,
  // and HTML entities & excluding NUL sentinels
  out = out.replace(/https?:\/\/[^\s<>"'`)\]\u0000]+/g, (rawMatch) => {
    const { url, trailing } = splitAutolinkUrl(rawMatch);
    if (!/^https?:\/\/\S/i.test(url)) return rawMatch;
    const idx =
      protectedLinks.push(
        `<a class="md-link" href="${url}" target="_blank" rel="noopener noreferrer">${url}</a>`
      ) - 1;
    return `\u0000LINK${idx}\u0000${trailing}`;
  });

  out = applyEmphasis(out);

  // Restore protected links, then restore inline code spans strictly outside HTML tags.
  out = restorePlaceholdersOutsideTags(
    out,
    /\u0000LINK(\d+)\u0000/g,
    (i) => protectedLinks[i] ?? ''
  );
  out = restorePlaceholdersOutsideTags(
    out,
    /\u0000CODE(\d+)\u0000/g,
    (i) => codeSpans[i] ?? ''
  );
  // Last, so every tag this function emits already exists and ids sitting inside an attribute
  // (a worktree path in a file chip, say) are skipped rather than rewritten. Records the id only;
  // the session's name is filled in afterwards, because this output is cached by source text.
  out = markAgentIdCandidates(out);
  return out;
}

const BOX_DRAWING_RE = /[┌┐└┘├┤┬┴┼─│═║╔╗╚╝╠╣╦╩╬▲▼◄►╭╮╰╯━┃┏┓┗┛┣┫┳┻╋]/;
const BOX_DRAWING_GLOBAL_RE = /[┌┐└┘├┤┬┴┼─│═║╔╗╚╝╠╣╦╩╬▲▼◄►╭╮╰╯━┃┏┓┗┛┣┫┳┻╋]/g;
const ASCII_BORDER_RE = /\+[-=]{2,}\+/;
const ASCII_PIPE_BOX_RE = /^\s*\|.*\|\s*$/;
const ASCII_ARROW_RE = /(?:-->|<--|==>|<=+|--->|<---)/;
const ASCII_STEM_RE = /^\s*(?:[|\\/^v]|\/\s*\\|\\\s*\/)\s*$/;
const ASCII_VERTICAL_TAIL_RE = /[│|v^▼▲\\\/]\s*$/;

function isAsciiDiagramLine(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed) return false;
  if (/^```/.test(trimmed)) return false;
  if (/^(-{3,}|\*{3,}|_{3,})$/.test(trimmed)) return false;
  if (BOX_DRAWING_RE.test(line)) return true;
  if (ASCII_BORDER_RE.test(line)) return true;
  if (ASCII_PIPE_BOX_RE.test(line)) return true;
  if (ASCII_STEM_RE.test(line)) return true;
  if (
    ASCII_ARROW_RE.test(line) &&
    (/^\s{2,}/.test(line) || /[+[\]|]/.test(line) || /^(?:-->|<--|==>|<==)/.test(trimmed))
  ) {
    return true;
  }
  return false;
}

function isSingleLineStrongAscii(line: string): boolean {
  const boxMatches = line.match(BOX_DRAWING_GLOBAL_RE);
  if (boxMatches && boxMatches.length >= 2) return true;
  if (ASCII_BORDER_RE.test(line)) return true;
  return false;
}

function splitTableCells(line: string): string[] {
  const trimmed = line.trim().replace(/^\|/, '').replace(/\|$/, '');
  const cells: string[] = [];
  let cur = '';
  let inCode = false;
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (ch === '\\' && trimmed[i + 1] === '|') {
      cur += '|';
      i++;
      continue;
    }
    if (ch === '`') {
      inCode = !inCode;
      cur += ch;
      continue;
    }
    if (ch === '|' && !inCode) {
      cells.push(cur.trim());
      cur = '';
      continue;
    }
    cur += ch;
  }
  cells.push(cur.trim());
  return cells;
}

function isTableSeparator(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes('|') || !trimmed.includes('-')) return false;
  const cells = splitTableCells(trimmed);
  return cells.length > 0 && cells.every((c) => /^:?-{2,}:?$/.test(c));
}

/**
 * Rendered HTML shared across every `AeMarkdown` instance, keyed by source text.
 *
 * `renderMarkdownSource` below is a pure function of `props.text` — it reads no other prop and
 * no reactive state — so the same input always yields the same markup. Without this, switching
 * to a session re-parsed every message in its window from scratch, which is the bulk of what
 * made a switch feel heavy. A per-instance `computed` cannot help there: the instances are new.
 *
 * Bounded and evicted oldest-first (Map preserves insertion order) so a long session cannot
 * grow this without limit.
 */
const RENDER_CACHE_LIMIT = 400;
const renderCache = new Map<string, string>();

function cachedRender(src: string): string {
  const hit = renderCache.get(src);
  if (hit !== undefined) {
    // Refresh recency so hot messages survive eviction.
    renderCache.delete(src);
    renderCache.set(src, hit);
    return hit;
  }
  const html = renderMarkdownSource(src);
  renderCache.set(src, html);
  if (renderCache.size > RENDER_CACHE_LIMIT) {
    const oldest = renderCache.keys().next().value;
    if (oldest !== undefined) renderCache.delete(oldest);
  }
  return html;
}

const segments = computed(() =>
  splitMarkdownWithMermaidSegments(props.text || '').map((seg) =>
    seg.kind === 'markdown'
      ? { kind: 'markdown' as const, html: seg.text.trim() ? cachedRender(seg.text) : '' }
      : { kind: 'mermaid' as const, code: seg.code }
  )
);

const hasTableBlocks = computed(() =>
  segments.value.some((seg) => seg.kind === 'markdown' && seg.html.includes('md-table-block'))
);

const hasAgentIdRefs = computed(() =>
  segments.value.some((seg) => seg.kind === 'markdown' && seg.html.includes(AGENT_ID_CLASS))
);

function renderMarkdownSource(src: string): string {

  const lines = src.split('\n');
  const html: string[] = [];
  let inCode = false;
  let codeLang = '';
  let codeBuf: string[] = [];
  let inUl = false;
  let inOl = false;
  let inOlLiOpen = false;
  let inOlNestedUl = false;
  let olExpectedNum = 1;
  let paraBuf: string[] = [];

  const flushPara = () => {
    if (paraBuf.length === 0) return;
    html.push(`<p class="md-p">${paraBuf.map(renderInline).join('<br />')}</p>`);
    paraBuf = [];
  };

  const closeUl = () => {
    if (inUl) {
      html.push('</ul>');
      inUl = false;
    }
  };

  const closeOl = () => {
    if (inOlNestedUl) {
      html.push('</ul>');
      inOlNestedUl = false;
    }
    if (inOlLiOpen) {
      html.push('</li>');
      inOlLiOpen = false;
    }
    if (inOl) {
      html.push('</ol>');
      inOl = false;
      olExpectedNum = 1;
    }
  };

  const closeLists = () => {
    closeUl();
    closeOl();
  };

  const isTableStartAt = (idx: number): boolean => {
    if (idx >= lines.length - 1) return false;
    const t = lines[idx].trim();
    return t.includes('|') && isTableSeparator(lines[idx + 1]);
  };

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    const fence = inCode ? line.match(/^\s*```\s*$/) : line.match(/^\s*```(\w*)\s*$/);
    if (fence) {
      if (!inCode) {
        flushPara();
        closeLists();
        inCode = true;
        codeLang = fence[1] || '';
        codeBuf = [];
      } else {
        const langBadge = codeLang
          ? `<div class="md-code-lang">${escapeHtml(codeLang)}</div>`
          : '';
        html.push(
          `<div class="md-code-wrap">${langBadge}${CODE_BLOCK_COPY_BTN_HTML}<pre class="md-pre"><code>${escapeHtml(
            codeBuf.join('\n')
          )}</code></pre></div>`
        );
        inCode = false;
        codeLang = '';
        codeBuf = [];
      }
      continue;
    }

    if (inCode) {
      codeBuf.push(line);
      continue;
    }

    // Outside fenced code blocks, detect unfenced ASCII diagrams/graphs BEFORE line.trim()
    // so leading spaces and box-drawing alignment are preserved verbatim.
    if (!isTableStartAt(i) && isAsciiDiagramLine(line)) {
      const asciiLines: string[] = [line];
      let j = i + 1;
      while (j < lines.length) {
        const candidate = lines[j];
        if (!candidate.trim()) break;
        if (/^\s*```/.test(candidate)) break;
        if (isTableStartAt(j)) break;
        if (isAsciiDiagramLine(candidate)) {
          asciiLines.push(candidate);
          j++;
          continue;
        }
        const prev = asciiLines[asciiLines.length - 1];
        if (
          /^\s+\[[^\]]+\]/.test(candidate) &&
          (ASCII_STEM_RE.test(prev) || ASCII_VERTICAL_TAIL_RE.test(prev))
        ) {
          asciiLines.push(candidate);
          j++;
          continue;
        }
        break;
      }
      if (
        asciiLines.length >= 2 ||
        (asciiLines.length === 1 && isSingleLineStrongAscii(asciiLines[0]))
      ) {
        flushPara();
        closeLists();
        html.push(
          `<div class="md-code-wrap md-ascii-wrap">${CODE_BLOCK_COPY_BTN_HTML}<pre class="md-pre md-pre--ascii"><code>${escapeHtml(
            asciiLines.join('\n')
          )}</code></pre></div>`
        );
        i = j - 1;
        continue;
      }
    }

    const trimmed = line.trim();
    if (!trimmed) {
      flushPara();
      closeUl();
      if (inOl) {
        // Keep active <ol> open across a single blank line when the next line continues the list
        const nextLine = i + 1 < lines.length ? lines[i + 1] : '';
        const nextTrimmed = nextLine.trim();
        const continuesOl =
          nextTrimmed.length > 0 &&
          (/^\d+\.\s+/.test(nextTrimmed) ||
            (/^(?: {2,}|\t)\S/.test(nextLine) && !/^\s*```/.test(nextLine)));
        if (!continuesOl) {
          closeOl();
        }
      }
      continue;
    }

    // GFM Markdown Table: header row + separator row (`|---|---|`) + body rows
    if (isTableStartAt(i)) {
      flushPara();
      closeLists();
      const headers = splitTableCells(trimmed);
      i += 2; // skip header & separator
      const rows: string[][] = [];
      while (i < lines.length && lines[i].trim().includes('|') && !lines[i].trim().startsWith('```')) {
        rows.push(splitTableCells(lines[i]));
        i++;
      }
      i--; // outer loop will increment

      const thead = `<thead><tr>${headers
        .map((h) => `<th>${renderInline(h)}</th>`)
        .join('')}</tr></thead>`;
      const tbody = `<tbody>${rows
        .map(
          (r) =>
            `<tr>${headers
              .map((_, idx) => `<td>${renderInline(r[idx] ?? '')}</td>`)
              .join('')}</tr>`
        )
        .join('')}</tbody>`;
      const tableBar =
        '<div class="md-table-bar"><button type="button" class="md-table-fit-btn" aria-pressed="false">Fit screen</button></div>';
      html.push(
        `<div class="md-table-block">${tableBar}<div class="md-table-wrap"><table class="md-table">${thead}${tbody}</table></div></div>`
      );
      continue;
    }

    if (/^(-{3,}|\*{3,}|_{3,})$/.test(trimmed)) {
      flushPara();
      closeLists();
      html.push('<hr class="md-hr" />');
      continue;
    }

    const heading = trimmed.match(/^(#{1,4})\s+(.+)$/);
    if (heading) {
      flushPara();
      closeLists();
      const level = heading[1].length;
      html.push(`<div class="md-h md-h${level}">${renderInline(heading[2])}</div>`);
      continue;
    }

    // Indented nested bullets inside an active <ol> item
    if (inOl && inOlLiOpen) {
      const nestedUl = line.match(/^(?: {2,}|\t)[-*•]\s+(.+)$/);
      if (nestedUl) {
        flushPara();
        if (!inOlNestedUl) {
          html.push('<ul class="md-list md-list--nested">');
          inOlNestedUl = true;
        }
        html.push(`<li>${renderInline(nestedUl[1])}</li>`);
        continue;
      }
    }

    const ol = trimmed.match(/^(\d+)\.\s+(.+)$/);
    if (ol) {
      flushPara();
      closeUl();
      const num = parseInt(ol[1], 10);
      if (!inOl) {
        const startAttr = Number.isFinite(num) && num !== 1 ? ` start="${num}"` : '';
        html.push(`<ol class="md-list md-list--ol"${startAttr}>`);
        inOl = true;
        olExpectedNum = Number.isFinite(num) ? num : 1;
      } else {
        if (inOlNestedUl) {
          html.push('</ul>');
          inOlNestedUl = false;
        }
        if (inOlLiOpen) {
          html.push('</li>');
          inOlLiOpen = false;
        }
      }
      if (Number.isFinite(num) && num !== 1 && num !== olExpectedNum) {
        html.push(`<li value="${num}">${renderInline(ol[2])}`);
        olExpectedNum = num + 1;
      } else {
        html.push(`<li>${renderInline(ol[2])}`);
        olExpectedNum += 1;
      }
      inOlLiOpen = true;
      continue;
    }

    const ul = trimmed.match(/^[-*•]\s+(.+)$/);
    if (ul) {
      flushPara();
      closeOl();
      if (!inUl) {
        html.push('<ul class="md-list">');
        inUl = true;
      }
      html.push(`<li>${renderInline(ul[1])}</li>`);
      continue;
    }

    if (trimmed.startsWith('> ')) {
      flushPara();
      closeLists();
      html.push(`<blockquote class="md-quote">${renderInline(trimmed.slice(2))}</blockquote>`);
      continue;
    }

    // Indented continuation line inside an active <ol> item
    if (inOl && inOlLiOpen && /^(?: {2,}|\t)\S/.test(line)) {
      flushPara();
      if (inOlNestedUl) {
        html.push('</ul>');
        inOlNestedUl = false;
      }
      html.push(`<div class="md-li-cont">${renderInline(trimmed)}</div>`);
      continue;
    }

    closeLists();
    paraBuf.push(trimmed);
  }

  if (inCode && codeBuf.length > 0) {
    html.push(
      `<div class="md-code-wrap">${CODE_BLOCK_COPY_BTN_HTML}<pre class="md-pre"><code>${escapeHtml(codeBuf.join('\n'))}</code></pre></div>`
    );
  }
  flushPara();
  closeLists();

  return html.join('');
}

/**
 * Fill in session names over the id markers the renderer left behind.
 *
 * Separate from rendering on purpose: `renderMarkdownSource` is cached by source text and shared
 * across every message, so a name baked into that HTML would outlive any rename. The marker
 * carries only `data-agent-id`, and this pass reads the current session list each time.
 *
 * An id that resolves to nothing is left as literal text. The pattern matches a *candidate* —
 * `fix-abcd1234` satisfies it too — so in a transcript an unrecognised token is far more likely to
 * be ordinary prose than a broken reference, and dressing it up as one would invent a problem.
 */
function nameAgentIdRefs() {
  if (!hasAgentIdRefs.value) return;
  const root = rootEl.value;
  if (!root) return;
  const spans = root.querySelectorAll(`span.${AGENT_ID_CLASS}`);
  if (spans.length === 0) return;
  const agentById = new Map<string, (typeof app.agents)[number]>();
  for (const a of app.agents) {
    agentById.set(a.entity_id, a);
  }
  for (const el of spans) {
    const id = agentIdFromElement(el);
    if (!id) continue;
    const session = agentById.get(id);
    const name = session?.name?.trim();
    if (!session || !name) continue;
    if (el.textContent !== name) {
      el.textContent = name;
    }
    // The id stays reachable: it is still in `data-agent-id`, and the tooltip spells it out so a
    // reader can check which session this actually is before acting on it.
    const nextTitle = `${name} — ${id} (${session.runtime}, ${session.status})`;
    if (el.getAttribute('title') !== nextTitle) {
      el.setAttribute('title', nextTitle);
    }
    if (!el.classList.contains(AGENT_ID_RESOLVED_CLASS)) {
      el.classList.add(AGENT_ID_RESOLVED_CLASS);
    }
  }
}

onMounted(() => {
  if (hasAgentIdRefs.value) {
    void nextTick(nameAgentIdRefs);
  }
});

// Re-run on re-render (the markup comes back undecorated from the cache) and on any rename or
// status change, so a stale name is never left on screen. Short-circuits before touching
// `app.agents` when this message contains no agent-id markers so fleet status ticks do zero work
// on ordinary messages.
watch(
  () => {
    if (!hasAgentIdRefs.value) return '';
    return app.agents.map((a) => `${a.entity_id}:${a.name}:${a.status}`).join('|');
  },
  (sig) => {
    if (!sig) return;
    void nextTick(nameAgentIdRefs);
  }
);

watch(segments, () => {
  if (hasAgentIdRefs.value) {
    void nextTick(nameAgentIdRefs);
  }
  syncTableOverflowObservers();
  if (hasTableBlocks.value) {
    void nextTick(updateTableOverflowFlags);
  }
});
</script>

<template>
  <div
    ref="rootEl"
    class="ae-md"
    :class="{ 'ae-md--android': isAndroid }"
    @click="handleMarkdownClick"
    @mouseover="handleMarkdownMouseOver"
  >
    <template v-for="(seg, idx) in segments" :key="idx">
      <!-- eslint-disable-next-line vue/no-v-html -->
      <div v-if="seg.kind === 'markdown'" class="ae-md-chunk" v-html="seg.html" />
      <AeMermaidBlock v-else :code="seg.code" />
    </template>
  </div>
</template>

<style scoped>
.ae-md {
  min-width: 0;
  max-width: 100%;
  font-size: 14.5px;
  font-weight: 400;
  line-height: 1.72;
  letter-spacing: -0.003em;
  color: color-mix(in srgb, var(--ae-text-primary) 88%, var(--ae-text-secondary));
  -webkit-font-smoothing: antialiased;
  overflow-wrap: anywhere;
  word-break: break-word;
}

:global(:root[data-ui-font='terminal-mono']) .ae-md {
  font-size: 13.5px;
  line-height: 1.66;
  letter-spacing: -0.01em;
}

:global(:root[data-ui-font='serif']) .ae-md {
  font-size: 15.5px;
  line-height: 1.76;
}

.ae-md :deep(strong),
.ae-md :deep(b) {
  color: var(--ae-text-primary);
  font-weight: 600;
}

.ae-md :deep(.md-p) {
  margin: 0 0 18px;
  min-width: 0;
  max-width: 100%;
}

.ae-md :deep(.md-list + .md-p),
.ae-md :deep(.md-code-wrap + .md-p),
.ae-md :deep(.md-table-block + .md-p) {
  margin-top: 22px;
}

.ae-md :deep(.md-p:last-child) {
  margin-bottom: 0;
}

/* The looser rhythm is for gaps *between* blocks; it must not turn into padding around the
   message itself, so the outermost blocks give their outer margins back. */
.ae-md :deep(.md-list:first-child),
.ae-md :deep(.md-code-wrap:first-child),
.ae-md :deep(.md-quote:first-child),
.ae-md :deep(.md-table-block:first-child),
.ae-md :deep(.md-hr:first-child) {
  margin-top: 0;
}

.ae-md :deep(.md-code-wrap:last-child),
.ae-md :deep(.md-quote:last-child),
.ae-md :deep(.md-table-block:last-child),
.ae-md :deep(.md-hr:last-child) {
  margin-bottom: 0;
}

.ae-md :deep(.md-h) {
  font-weight: 650;
  line-height: 1.38;
  letter-spacing: -0.01em;
  margin: 28px 0 12px;
  color: var(--ae-text-primary);
}

.ae-md :deep(.md-h:first-child) {
  margin-top: 0;
}

.ae-md :deep(.md-h1) {
  font-size: 19px;
  padding-bottom: 6px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.ae-md :deep(.md-h2) {
  font-size: 17px;
  padding-bottom: 5px;
  border-bottom: 1px solid var(--ae-border-subtle);
}

.ae-md :deep(.md-h3) {
  font-size: 15.5px;
}

.ae-md :deep(.md-list) {
  margin: 14px 0 18px;
  padding-left: 22px;
  min-width: 0;
  max-width: 100%;
}

.ae-md :deep(.md-list > li) {
  line-height: 1.75;
  padding-left: 2px;
}

.ae-md :deep(.md-list > li::marker) {
  color: var(--ae-text-muted);
}

.ae-md :deep(.md-list > li + li) {
  margin-top: 10px;
}

.ae-md :deep(.md-list--ol) {
  list-style-type: decimal;
}

.ae-md :deep(.md-list--nested) {
  margin: 10px 0 6px;
  padding-left: 20px;
  list-style-type: disc;
}

.ae-md :deep(.md-list--nested > li + li) {
  margin-top: 6px;
}

.ae-md :deep(.md-li-cont) {
  margin-top: 6px;
}

.ae-md :deep(.md-list:last-child) {
  margin-bottom: 0;
}

/*
 * An agent_id that resolved to a session: shown as the session's name.
 *
 * Only the resolved state is styled. An unresolved marker keeps the raw id and must look exactly
 * like the prose around it, because the pattern matches candidates and a false positive should
 * leave no trace.
 */
.ae-md :deep(.md-agent-id--resolved) {
  font-weight: 500;
  padding: 0.02em 0.26em;
  border-radius: 4px;
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
  cursor: help;
  -webkit-box-decoration-break: clone;
  box-decoration-break: clone;
  overflow-wrap: anywhere;
}

.ae-md :deep(.md-inline-code) {
  font-family: var(--ae-font-mono);
  font-size: 0.855em;
  font-weight: 400;
  line-height: 1.3;
  padding: 0.08em 0.34em;
  border-radius: 4px;
  background: var(--ae-md-code-bg);
  border: none;
  color: var(--ae-md-code-fg);
  -webkit-box-decoration-break: clone;
  box-decoration-break: clone;
  overflow-wrap: anywhere;
  word-break: break-word;
}

.ae-md :deep(.md-file-chip) {
  display: inline-flex;
  align-items: baseline;
  gap: 1px;
  padding: 0.06em 0.36em;
  margin: 0 1px;
  border-radius: 4px;
  border: 1px solid var(--ae-md-file-border);
  background: var(--ae-md-file-bg);
  color: var(--ae-md-file-fg);
  font-family: var(--ae-font-mono);
  font-size: 0.84em;
  font-weight: 450;
  line-height: 1.3;
  vertical-align: baseline;
  cursor: pointer;
  transition: background-color 120ms ease, border-color 120ms ease, color 120ms ease;
}

.ae-md :deep(.md-file-chip:hover) {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
  background: color-mix(in srgb, var(--ae-text-primary) 10%, transparent);
}

.ae-md :deep(.md-file-chip--copied) {
  border-color: var(--ae-emerald-border);
  background: var(--ae-emerald-bg);
  color: var(--ae-emerald-fg);
}

.ae-md :deep(.md-file-chip--opened) {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.ae-md :deep(.md-file-chip__lines) {
  color: var(--ae-md-file-lines);
  font-weight: 400;
}

.ae-md :deep(.md-code-wrap) {
  position: relative;
  margin: 18px 0;
  max-width: 100%;
  min-width: 0;
  border-radius: 8px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-md-block-bg);
  overflow: hidden;
}

.ae-md :deep(.md-code-lang) {
  padding: 5px 12px;
  font-family: var(--ae-font-mono);
  font-size: 11.5px;
  font-weight: 550;
  color: var(--ae-text-secondary);
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-md-block-header);
}

.ae-md :deep(.md-pre) {
  margin: 0;
  padding: 11px 13px;
  max-width: 100%;
  white-space: pre;
  overflow-x: auto;
  word-break: normal;
  overflow-wrap: normal;
  -webkit-overflow-scrolling: touch;
  overscroll-behavior-x: contain;
  font-family: var(--ae-font-mono);
  font-size: 13.5px;
  line-height: 1.55;
  color: var(--ae-md-block-fg);
}

.ae-md :deep(.md-pre--ascii) {
  line-height: 1.32;
  font-size: 12.5px;
}

.ae-md :deep(.md-quote) {
  margin: 16px 0;
  padding: 9px 14px;
  border-radius: 0 7px 7px 0;
  border-left: 3px solid var(--ae-md-quote-border);
  background: var(--ae-md-quote-bg);
  color: var(--ae-md-quote-fg);
}

.ae-md :deep(.md-link) {
  color: var(--ae-text-primary);
  text-decoration: underline;
  text-decoration-color: color-mix(in srgb, var(--ae-accent-primary) 55%, transparent);
  text-underline-offset: 3px;
  overflow-wrap: anywhere;
  transition: color 120ms ease, text-decoration-color 120ms ease;
}

.ae-md :deep(.md-link:hover) {
  color: var(--ae-accent-primary);
  text-decoration-color: var(--ae-accent-primary);
}

.ae-md :deep(.md-hr) {
  border: none;
  border-top: 1px solid var(--ae-border-subtle);
  margin: 22px 0;
}

.ae-md :deep(.md-table-block) {
  margin: 18px 0;
  width: 100%;
  max-width: 100%;
  min-width: 0;
}

.ae-md :deep(.md-table-bar) {
  display: none;
  justify-content: flex-end;
  margin-bottom: 5px;
}

.ae-md--android :deep(.md-table-block--overflowing .md-table-bar),
.ae-md--android :deep(.md-table-block--fit .md-table-bar) {
  display: flex;
}

@media (max-width: 820px) {
  .ae-md :deep(.md-table-block--overflowing .md-table-bar),
  .ae-md :deep(.md-table-block--fit .md-table-bar) {
    display: flex;
  }
}

.ae-md :deep(.md-table-fit-btn) {
  padding: 4px 10px;
  border-radius: 999px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 11px;
  font-weight: 550;
  line-height: 1.2;
  cursor: pointer;
}

.ae-md :deep(.md-table-fit-btn[aria-pressed='true']) {
  border-color: var(--ae-accent-border);
  background: var(--ae-accent-primary-soft);
  color: var(--ae-accent-primary);
}

.ae-md :deep(.md-table-wrap) {
  margin: 0;
  width: 100%;
  max-width: 100%;
  overflow-x: auto;
  overflow-y: hidden;
  -webkit-overflow-scrolling: touch;
  overscroll-behavior-x: contain;
  border-radius: 8px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
}

.ae-md :deep(.md-table-block--fit .md-table-wrap) {
  overflow-x: hidden;
}

.ae-md :deep(.md-table-block--fit .md-table) {
  width: 100%;
  min-width: 0;
  table-layout: fixed;
  font-size: 11px;
  line-height: 1.38;
}

.ae-md :deep(.md-table-block--fit .md-table th),
.ae-md :deep(.md-table-block--fit .md-table td) {
  padding: 5px 6px;
  min-width: 0;
  max-width: none;
  white-space: normal;
  word-break: break-word;
  overflow-wrap: anywhere;
}

.ae-md :deep(.md-table-block--fit .md-table .md-inline-code) {
  font-size: 10.5px;
  padding: 0 3px;
  word-break: break-word;
  overflow-wrap: anywhere;
}

.ae-md :deep(.md-table) {
  width: max-content;
  min-width: 100%;
  border-collapse: collapse;
  font-size: 12.5px;
  line-height: 1.5;
}

.ae-md :deep(.md-table th),
.ae-md :deep(.md-table td) {
  padding: 7px 11px;
  text-align: left;
  vertical-align: top;
  border-bottom: 1px solid var(--ae-border-subtle);
  word-break: normal;
  overflow-wrap: break-word;
}

.ae-md :deep(.md-table th) {
  font-size: 11px;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.03em;
  color: var(--ae-text-muted);
  background: var(--ae-bg-elevated);
  white-space: nowrap;
}

.ae-md :deep(.md-table td) {
  min-width: 72px;
  max-width: 280px;
}

.ae-md :deep(.md-table .md-inline-code) {
  word-break: normal;
  overflow-wrap: break-word;
}

.ae-md :deep(.md-table tbody tr:nth-child(even) td) {
  background: color-mix(in srgb, var(--ae-bg-surface) 58%, transparent);
}

.ae-md :deep(.md-table tbody tr:last-child td) {
  border-bottom: none;
}

.ae-md :deep(.md-table tbody tr:hover td) {
  background: var(--ae-bg-hover);
}
</style>

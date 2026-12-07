<script setup lang="ts">
import { computed, ref, watch } from 'vue';

export interface DiffInlineSeg {
  text: string;
  changed: boolean;
}

export interface DiffRow {
  kind: 'add' | 'del' | 'ctx' | 'note';
  oldLine: number | null;
  newLine: number | null;
  text: string;
  segments?: DiffInlineSeg[];
}

export interface DiffSplitRow {
  left: {
    kind: 'del' | 'ctx' | 'empty' | 'note';
    line: number | null;
    text: string;
    segments?: DiffInlineSeg[];
  };
  right: {
    kind: 'add' | 'ctx' | 'empty' | 'note';
    line: number | null;
    text: string;
    segments?: DiffInlineSeg[];
  };
}

export interface DiffHunk {
  header: string;
  range: string;
  context: string;
  rows: DiffRow[];
  splitRows: DiffSplitRow[];
}

export interface DiffFileSection {
  id: string;
  path: string;
  oldPath?: string;
  status: 'A' | 'D' | 'R' | 'M';
  isBinary: boolean;
  additions: number;
  deletions: number;
  hunks: DiffHunk[];
}

const props = withDefaults(
  defineProps<{
    diff: string;
    defaultFileName?: string | null;
    compact?: boolean;
    maxLines?: number;
    truncated?: boolean;
    showVsCodeButton?: boolean;
    hideToolbar?: boolean;
    hideSingleFileHeader?: boolean;
  }>(),
  {
    defaultFileName: null,
    compact: false,
    maxLines: 0,
    truncated: false,
    showVsCodeButton: false,
    hideToolbar: false,
    hideSingleFileHeader: false,
  }
);

const emit = defineEmits<{
  (e: 'open-vscode', path: string): void;
  (e: 'copy-path', path: string): void;
}>();

const viewMode = ref<'unified' | 'split'>('unified');
const wrapLines = ref(false);
const collapsedFiles = ref<Record<string, boolean>>({});
const copiedPath = ref<string | null>(null);

watch(
  () => props.diff,
  () => {
    collapsedFiles.value = {};
  }
);

function cleanGitPath(raw: string): string {
  let p = raw.trim();
  if (p.startsWith('"') && p.endsWith('"')) {
    p = p.slice(1, -1);
  }
  if (p.startsWith('a/') || p.startsWith('b/')) {
    return p.slice(2);
  }
  return p;
}

function computeInlineDiff(oldText: string, newText: string): {
  oldSegs: DiffInlineSeg[];
  newSegs: DiffInlineSeg[];
} {
  if (!oldText && !newText) {
    return { oldSegs: [{ text: '', changed: false }], newSegs: [{ text: '', changed: false }] };
  }
  // Skip expensive work on ultra-long minified lines
  if (oldText.length > 600 || newText.length > 600) {
    return {
      oldSegs: [{ text: oldText, changed: false }],
      newSegs: [{ text: newText, changed: false }],
    };
  }

  let prefix = 0;
  const minLen = Math.min(oldText.length, newText.length);
  while (prefix < minLen && oldText.charCodeAt(prefix) === newText.charCodeAt(prefix)) {
    prefix++;
  }

  let suffix = 0;
  while (
    suffix < minLen - prefix &&
    oldText.charCodeAt(oldText.length - 1 - suffix) ===
      newText.charCodeAt(newText.length - 1 - suffix)
  ) {
    suffix++;
  }

  const oldMid = oldText.slice(prefix, oldText.length - suffix);
  const newMid = newText.slice(prefix, newText.length - suffix);

  // If almost the entire line changed (>85% with negligible common anchor), keep line-level tint clean
  const commonLen = prefix + suffix;
  const maxLen = Math.max(oldText.length, newText.length, 1);
  if (commonLen < 3 || commonLen / maxLen < 0.18) {
    return {
      oldSegs: [{ text: oldText, changed: false }],
      newSegs: [{ text: newText, changed: false }],
    };
  }

  const build = (full: string, mid: string): DiffInlineSeg[] => {
    const out: DiffInlineSeg[] = [];
    if (prefix > 0) out.push({ text: full.slice(0, prefix), changed: false });
    if (mid.length > 0) out.push({ text: mid, changed: true });
    if (suffix > 0) out.push({ text: full.slice(full.length - suffix), changed: false });
    return out;
  };

  return {
    oldSegs: build(oldText, oldMid),
    newSegs: build(newText, newMid),
  };
}

function finalizeHunk(hunk: DiffHunk) {
  const rows = hunk.rows;
  const splitRows: DiffSplitRow[] = [];
  let i = 0;

  while (i < rows.length) {
    const row = rows[i];
    if (row.kind === 'ctx' || row.kind === 'note') {
      splitRows.push({
        left: { kind: row.kind, line: row.oldLine, text: row.text },
        right: { kind: row.kind, line: row.newLine, text: row.text },
      });
      i++;
      continue;
    }

    const dels: DiffRow[] = [];
    const adds: DiffRow[] = [];
    while (i < rows.length && rows[i].kind === 'del') {
      dels.push(rows[i]);
      i++;
    }
    while (i < rows.length && rows[i].kind === 'add') {
      adds.push(rows[i]);
      i++;
    }

    const pairCount = Math.min(dels.length, adds.length);
    for (let k = 0; k < pairCount; k++) {
      const { oldSegs, newSegs } = computeInlineDiff(dels[k].text, adds[k].text);
      dels[k].segments = oldSegs;
      adds[k].segments = newSegs;
    }

    const maxCount = Math.max(dels.length, adds.length);
    for (let k = 0; k < maxCount; k++) {
      const d = dels[k];
      const a = adds[k];
      splitRows.push({
        left: d
          ? { kind: 'del', line: d.oldLine, text: d.text, segments: d.segments }
          : { kind: 'empty', line: null, text: '' },
        right: a
          ? { kind: 'add', line: a.newLine, text: a.text, segments: a.segments }
          : { kind: 'empty', line: null, text: '' },
      });
    }
  }

  hunk.splitRows = splitRows;
}

const parsedFiles = computed<DiffFileSection[]>(() => {
  const raw = (props.diff ?? '').replace(/\r\n/g, '\n');
  if (!raw.trim()) return [];

  const allLines = raw.split('\n');
  const limit = props.maxLines > 0 ? props.maxLines : allLines.length;
  const lines = allLines.slice(0, limit);

  const files: DiffFileSection[] = [];
  let curFile: DiffFileSection | null = null;
  let curHunk: DiffHunk | null = null;
  let oldLn = 0;
  let newLn = 0;

  const ensureFile = (fallbackName?: string): DiffFileSection => {
    if (!curFile) {
      const path = fallbackName || props.defaultFileName || 'diff';
      curFile = {
        id: `f-${files.length}-${path}`,
        path,
        status: 'M',
        isBinary: false,
        additions: 0,
        deletions: 0,
        hunks: [],
      };
      files.push(curFile);
    }
    return curFile;
  };

  for (let idx = 0; idx < lines.length; idx++) {
    const line = lines[idx];

    if (line.startsWith('diff --git ')) {
      if (curHunk) {
        finalizeHunk(curHunk);
        curHunk = null;
      }
      const match = line.match(/^diff --git (?:"?a\/(.+?)"?) (?:"?b\/(.+?)"?)$/);
      const oldP = match ? match[1] : '';
      const newP = match ? match[2] : line.slice('diff --git '.length).trim();
      curFile = {
        id: `f-${files.length}-${newP}`,
        path: newP || props.defaultFileName || 'file',
        oldPath: oldP && oldP !== newP ? oldP : undefined,
        status: 'M',
        isBinary: false,
        additions: 0,
        deletions: 0,
        hunks: [],
      };
      files.push(curFile);
      continue;
    }

    if (line.startsWith('new file mode ')) {
      ensureFile().status = 'A';
      continue;
    }
    if (line.startsWith('deleted file mode ')) {
      ensureFile().status = 'D';
      continue;
    }
    if (line.startsWith('rename from ')) {
      const f = ensureFile();
      f.status = 'R';
      f.oldPath = line.slice('rename from '.length).trim();
      continue;
    }
    if (line.startsWith('rename to ')) {
      const f = ensureFile();
      f.status = 'R';
      f.path = line.slice('rename to '.length).trim();
      continue;
    }
    if (line.startsWith('Binary files ') || line.startsWith('GIT binary patch')) {
      ensureFile().isBinary = true;
      continue;
    }
    if (
      line.startsWith('index ') ||
      line.startsWith('old mode ') ||
      line.startsWith('new mode ') ||
      line.startsWith('similarity index ') ||
      line.startsWith('dissimilarity index ')
    ) {
      continue;
    }

    if (line.startsWith('--- ')) {
      const f = ensureFile();
      const p = line.slice(4).trim();
      if (p === '/dev/null') {
        f.status = 'A';
      } else if (!f.path || f.path === 'diff') {
        f.path = cleanGitPath(p);
      }
      continue;
    }

    if (line.startsWith('+++ ')) {
      const f = ensureFile();
      const p = line.slice(4).trim();
      if (p === '/dev/null') {
        f.status = 'D';
      } else {
        const cleaned = cleanGitPath(p);
        if (cleaned) f.path = cleaned;
      }
      continue;
    }

    if (line.startsWith('@@')) {
      if (curHunk) finalizeHunk(curHunk);
      const f = ensureFile();
      const m = line.match(/^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@(.*)$/);
      oldLn = m ? Number(m[1]) : 1;
      newLn = m ? Number(m[3]) : 1;
      const range = m
        ? `@@ -${m[1]}${m[2] !== undefined ? ',' + m[2] : ''} +${m[3]}${m[4] !== undefined ? ',' + m[4] : ''} @@`
        : line;
      const context = m ? m[5].trim() : '';
      curHunk = {
        header: line,
        range,
        context,
        rows: [],
        splitRows: [],
      };
      f.hunks.push(curHunk);
      continue;
    }

    if (!curHunk) {
      // Ignore trailing empty line outside hunks
      if (line === '' && idx === lines.length - 1) continue;
      if (line.trim() === '') continue;
      const f = ensureFile();
      curHunk = { header: '', range: '', context: '', rows: [], splitRows: [] };
      f.hunks.push(curHunk);
      oldLn = 1;
      newLn = 1;
    }

    const f = ensureFile();
    if (line.startsWith('+')) {
      f.additions++;
      curHunk.rows.push({
        kind: 'add',
        oldLine: null,
        newLine: newLn++,
        text: line.slice(1),
      });
    } else if (line.startsWith('-')) {
      f.deletions++;
      curHunk.rows.push({
        kind: 'del',
        oldLine: oldLn++,
        newLine: null,
        text: line.slice(1),
      });
    } else if (line.startsWith('\\')) {
      curHunk.rows.push({
        kind: 'note',
        oldLine: null,
        newLine: null,
        text: line.slice(1).trim(),
      });
    } else {
      // Avoid phantom blank trailing line at EOF
      if (line === '' && idx === lines.length - 1) continue;
      curHunk.rows.push({
        kind: 'ctx',
        oldLine: oldLn++,
        newLine: newLn++,
        text: line.startsWith(' ') ? line.slice(1) : line,
      });
    }
  }

  if (curHunk) finalizeHunk(curHunk);
  return files;
});

const totalAdditions = computed(() =>
  parsedFiles.value.reduce((acc, f) => acc + f.additions, 0)
);
const totalDeletions = computed(() =>
  parsedFiles.value.reduce((acc, f) => acc + f.deletions, 0)
);
const hasMoreLines = computed(() => {
  if (props.maxLines <= 0) return false;
  return (props.diff ?? '').split('\n').length > props.maxLines;
});

const allCollapsed = computed(
  () =>
    parsedFiles.value.length > 0 &&
    parsedFiles.value.every((f) => Boolean(collapsedFiles.value[f.id]))
);

function toggleFile(id: string) {
  collapsedFiles.value = {
    ...collapsedFiles.value,
    [id]: !collapsedFiles.value[id],
  };
}

function toggleAllFiles() {
  const nextVal = !allCollapsed.value;
  const next: Record<string, boolean> = {};
  for (const f of parsedFiles.value) {
    next[f.id] = nextVal;
  }
  collapsedFiles.value = next;
}

function splitDirAndBase(path: string): { dir: string; base: string } {
  const norm = path.replace(/\\/g, '/');
  const slash = norm.lastIndexOf('/');
  if (slash < 0) return { dir: '', base: norm };
  return { dir: norm.slice(0, slash + 1), base: norm.slice(slash + 1) };
}

function statPips(ins: number, del: number): Array<'add' | 'del' | 'muted'> {
  const total = ins + del;
  if (total === 0) return ['muted', 'muted', 'muted', 'muted', 'muted'];
  const addPips = ins > 0 ? Math.max(1, Math.round((ins / total) * 5)) : 0;
  let delPips = del > 0 ? Math.max(1, Math.round((del / total) * 5)) : 0;
  let adjAdd = addPips;
  while (adjAdd + delPips > 5) {
    if (adjAdd >= delPips && adjAdd > 1) adjAdd--;
    else if (delPips > 1) delPips--;
    else break;
  }
  const pips: Array<'add' | 'del' | 'muted'> = [];
  for (let i = 0; i < adjAdd; i++) pips.push('add');
  for (let i = 0; i < delPips; i++) pips.push('del');
  while (pips.length < 5) pips.push('muted');
  return pips;
}

function statusBadgeLabel(st: DiffFileSection['status']): string {
  switch (st) {
    case 'A':
      return 'Added';
    case 'D':
      return 'Deleted';
    case 'R':
      return 'Renamed';
    default:
      return 'Modified';
  }
}

async function copyFilePath(path: string) {
  emit('copy-path', path);
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(path);
      copiedPath.value = path;
      setTimeout(() => {
        if (copiedPath.value === path) copiedPath.value = null;
      }, 1400);
    } catch {
      // ignore clipboard errors
    }
  }
}

const effectiveMode = computed<'unified' | 'split'>(() =>
  props.compact ? 'unified' : viewMode.value
);
</script>

<template>
  <div
    class="ae-diff"
    :class="{
      'ae-diff--compact': compact,
      'ae-diff--wrap': wrapLines,
    }"
  >
    <!-- Diff Controls Toolbar -->
    <div v-if="!hideToolbar && parsedFiles.length > 0" class="ae-diff__toolbar">
      <div class="ae-diff__summary mono">
        <span class="ae-diff__file-count">
          {{ parsedFiles.length }} {{ parsedFiles.length === 1 ? 'file' : 'files' }}
        </span>
        <span class="ae-diff__stat-ins">+{{ totalAdditions }}</span>
        <span class="ae-diff__stat-del">-{{ totalDeletions }}</span>
        <span v-if="truncated" class="ae-diff__trunc-pill">Preview truncated</span>
      </div>

      <div class="ae-diff__controls">
        <div v-if="!compact" class="ae-diff__seg" role="tablist" aria-label="Diff View Mode">
          <button
            type="button"
            role="tab"
            class="ae-diff__seg-btn"
            :class="{ 'ae-diff__seg-btn--active': viewMode === 'unified' }"
            @click="viewMode = 'unified'"
          >
            Unified
          </button>
          <button
            type="button"
            role="tab"
            class="ae-diff__seg-btn ae-diff__seg-btn--split"
            :class="{ 'ae-diff__seg-btn--active': viewMode === 'split' }"
            @click="viewMode = 'split'"
          >
            Split
          </button>
        </div>

        <button
          type="button"
          class="ae-diff__tool-btn"
          :class="{ 'ae-diff__tool-btn--active': wrapLines }"
          title="Toggle line wrapping"
          @click="wrapLines = !wrapLines"
        >
          Wrap
        </button>

        <button
          v-if="parsedFiles.length > 1"
          type="button"
          class="ae-diff__tool-btn"
          @click="toggleAllFiles"
        >
          {{ allCollapsed ? 'Expand all' : 'Collapse all' }}
        </button>
      </div>
    </div>

    <!-- Empty State -->
    <div v-if="parsedFiles.length === 0" class="ae-diff__empty">
      No diff lines available for this selection.
    </div>

    <!-- Per-File Diff Cards -->
    <div v-else class="ae-diff__files">
      <section
        v-for="file in parsedFiles"
        :key="file.id"
        class="ae-diff__file"
        :class="{ 'ae-diff__file--collapsed': Boolean(collapsedFiles[file.id]) }"
      >
        <header
          v-if="!(hideSingleFileHeader && parsedFiles.length === 1)"
          class="ae-diff__file-head"
          @click="toggleFile(file.id)"
        >
          <div class="ae-diff__file-left">
            <svg
              viewBox="0 0 12 12"
              width="11"
              height="11"
              fill="none"
              class="ae-diff__chev"
              :class="{ 'ae-diff__chev--closed': Boolean(collapsedFiles[file.id]) }"
              aria-hidden="true"
            >
              <path
                d="M2.5 4.2L6 7.7l3.5-3.5"
                stroke="currentColor"
                stroke-width="1.4"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
            </svg>
            <span
              class="ae-diff__status mono"
              :class="`ae-diff__status--${file.status.toLowerCase()}`"
              :title="statusBadgeLabel(file.status)"
            >
              {{ file.status }}
            </span>
            <span class="ae-diff__filepath mono" :title="file.path">
              <template v-if="file.oldPath">
                <span class="ae-diff__dir">{{ file.oldPath }} → </span>
              </template>
              <span v-if="splitDirAndBase(file.path).dir" class="ae-diff__dir">{{
                splitDirAndBase(file.path).dir
              }}</span>
              <span class="ae-diff__base">{{ splitDirAndBase(file.path).base }}</span>
            </span>
          </div>

          <div class="ae-diff__file-right" @click.stop>
            <span class="ae-diff__file-stats mono">
              <span v-if="file.additions > 0" class="ae-diff__stat-ins">+{{ file.additions }}</span>
              <span v-if="file.deletions > 0" class="ae-diff__stat-del">-{{ file.deletions }}</span>
            </span>
            <span class="ae-diff__pips" aria-hidden="true">
              <span
                v-for="(pip, pIdx) in statPips(file.additions, file.deletions)"
                :key="pIdx"
                class="ae-diff__pip"
                :class="`ae-diff__pip--${pip}`"
              />
            </span>
            <button
              type="button"
              class="ae-diff__icon-btn"
              :title="copiedPath === file.path ? 'Copied!' : 'Copy file path'"
              @click="copyFilePath(file.path)"
            >
              <svg v-if="copiedPath === file.path" viewBox="0 0 16 16" width="12" height="12" fill="none">
                <path
                  d="M3.2 8.4l3 3L12.8 4.8"
                  stroke="currentColor"
                  stroke-width="1.6"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
              <svg v-else viewBox="0 0 16 16" width="12" height="12" fill="none">
                <rect x="5.5" y="5.5" width="7.5" height="7.5" rx="1.4" stroke="currentColor" stroke-width="1.3" />
                <path
                  d="M10.5 5.5V4.2A1.2 1.2 0 0 0 9.3 3H4.2A1.2 1.2 0 0 0 3 4.2v5.1a1.2 1.2 0 0 0 1.2 1.2h1.3"
                  stroke="currentColor"
                  stroke-width="1.3"
                />
              </svg>
            </button>
            <button
              v-if="showVsCodeButton"
              type="button"
              class="ae-diff__icon-btn"
              title="Open file in VS Code"
              @click="emit('open-vscode', file.path)"
            >
              <svg viewBox="0 0 16 16" width="12" height="12" fill="none">
                <path
                  d="M6.5 3.5H4A1.5 1.5 0 0 0 2.5 5v7A1.5 1.5 0 0 0 4 13.5h7a1.5 1.5 0 0 0 1.5-1.5V9.5M9.5 2.5h4v4M13.3 2.7 7.2 8.8"
                  stroke="currentColor"
                  stroke-width="1.3"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                />
              </svg>
            </button>
          </div>
        </header>

        <div v-if="!collapsedFiles[file.id]" class="ae-diff__body">
          <div v-if="file.isBinary" class="ae-diff__binary mono">
            Binary file changed — text diff unavailable.
          </div>

          <div v-else-if="file.hunks.length === 0" class="ae-diff__binary mono">
            File mode or rename metadata changed (no text hunks).
          </div>

          <!-- UNIFIED DIFF TABLE -->
          <div v-else-if="effectiveMode === 'unified'" class="ae-diff__scroll">
            <table class="ae-diff__table mono">
              <tbody>
                <template v-for="(hunk, hIdx) in file.hunks" :key="hIdx">
                  <tr v-if="hunk.header" class="ae-diff__hunk-row">
                    <td class="ae-diff__ln ae-diff__ln--hunk">···</td>
                    <td class="ae-diff__ln ae-diff__ln--hunk">···</td>
                    <td class="ae-diff__sign ae-diff__sign--hunk" />
                    <td class="ae-diff__code ae-diff__code--hunk">
                      <span class="ae-diff__hunk-range">{{ hunk.range }}</span>
                      <span v-if="hunk.context" class="ae-diff__hunk-ctx">{{ hunk.context }}</span>
                    </td>
                  </tr>
                  <tr
                    v-for="(row, rIdx) in hunk.rows"
                    :key="`${hIdx}-${rIdx}`"
                    class="ae-diff__row"
                    :class="`ae-diff__row--${row.kind}`"
                  >
                    <td class="ae-diff__ln">{{ row.oldLine ?? '' }}</td>
                    <td class="ae-diff__ln">{{ row.newLine ?? '' }}</td>
                    <td class="ae-diff__sign">
                      {{ row.kind === 'add' ? '+' : row.kind === 'del' ? '-' : '' }}
                    </td>
                    <td class="ae-diff__code">
                      <template v-if="row.segments">
                        <span
                          v-for="(seg, sIdx) in row.segments"
                          :key="sIdx"
                          :class="seg.changed ? `ae-diff__hl--${row.kind}` : ''"
                          >{{ seg.text }}</span
                        >
                      </template>
                      <template v-else>{{ row.text || ' ' }}</template>
                    </td>
                  </tr>
                </template>
              </tbody>
            </table>
          </div>

          <!-- SPLIT (SIDE-BY-SIDE) DIFF TABLE -->
          <div v-else class="ae-diff__scroll">
            <table class="ae-diff__table ae-diff__table--split mono">
              <colgroup>
                <col class="col-ln" />
                <col class="col-sign" />
                <col class="col-code" />
                <col class="col-ln" />
                <col class="col-sign" />
                <col class="col-code" />
              </colgroup>
              <tbody>
                <template v-for="(hunk, hIdx) in file.hunks" :key="hIdx">
                  <tr v-if="hunk.header" class="ae-diff__hunk-row">
                    <td class="ae-diff__ln ae-diff__ln--hunk">···</td>
                    <td class="ae-diff__sign ae-diff__sign--hunk" />
                    <td class="ae-diff__code ae-diff__code--hunk" colspan="4">
                      <span class="ae-diff__hunk-range">{{ hunk.range }}</span>
                      <span v-if="hunk.context" class="ae-diff__hunk-ctx">{{ hunk.context }}</span>
                    </td>
                  </tr>
                  <tr v-for="(sr, rIdx) in hunk.splitRows" :key="`${hIdx}-${rIdx}`" class="ae-diff__split-row">
                    <td class="ae-diff__ln" :class="`ae-diff__cell--${sr.left.kind}`">
                      {{ sr.left.line ?? '' }}
                    </td>
                    <td class="ae-diff__sign" :class="`ae-diff__cell--${sr.left.kind}`">
                      {{ sr.left.kind === 'del' ? '-' : '' }}
                    </td>
                    <td
                      class="ae-diff__code ae-diff__split-left"
                      :class="`ae-diff__cell--${sr.left.kind}`"
                    >
                      <template v-if="sr.left.segments">
                        <span
                          v-for="(seg, sIdx) in sr.left.segments"
                          :key="sIdx"
                          :class="seg.changed ? 'ae-diff__hl--del' : ''"
                          >{{ seg.text }}</span
                        >
                      </template>
                      <template v-else>{{ sr.left.text || ' ' }}</template>
                    </td>
                    <td class="ae-diff__ln" :class="`ae-diff__cell--${sr.right.kind}`">
                      {{ sr.right.line ?? '' }}
                    </td>
                    <td class="ae-diff__sign" :class="`ae-diff__cell--${sr.right.kind}`">
                      {{ sr.right.kind === 'add' ? '+' : '' }}
                    </td>
                    <td class="ae-diff__code" :class="`ae-diff__cell--${sr.right.kind}`">
                      <template v-if="sr.right.segments">
                        <span
                          v-for="(seg, sIdx) in sr.right.segments"
                          :key="sIdx"
                          :class="seg.changed ? 'ae-diff__hl--add' : ''"
                          >{{ seg.text }}</span
                        >
                      </template>
                      <template v-else>{{ sr.right.text || ' ' }}</template>
                    </td>
                  </tr>
                </template>
              </tbody>
            </table>
          </div>
        </div>
      </section>
    </div>

    <div v-if="hasMoreLines" class="ae-diff__more-note mono">
      Showing first {{ maxLines }} lines — open Full Diff Review to inspect all changes.
    </div>
  </div>
</template>

<style scoped>
.ae-diff {
  display: flex;
  flex-direction: column;
  gap: 10px;
  min-width: 0;
  color: var(--ae-text-primary);
}

.ae-diff--compact {
  gap: 6px;
}

.ae-diff__toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  flex-wrap: wrap;
  padding: 6px 10px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
}

.ae-diff__summary {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
  flex-wrap: wrap;
}

.ae-diff__file-count {
  color: var(--ae-text-secondary);
  font-weight: 600;
}

.ae-diff__stat-ins {
  color: var(--ae-emerald-fg, #34d399);
  font-weight: 600;
}

.ae-diff__stat-del {
  color: var(--ae-rose-fg, #fb7185);
  font-weight: 600;
}

.ae-diff__trunc-pill {
  padding: 1px 6px;
  border-radius: 4px;
  background: rgba(245, 158, 11, 0.14);
  color: var(--ae-amber-fg, #fbbf24);
  font-size: 10.5px;
}

.ae-diff__controls {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex-wrap: wrap;
}

.ae-diff__seg {
  display: inline-flex;
  border: 1px solid var(--ae-border-subtle);
  border-radius: 6px;
  overflow: hidden;
  background: var(--ae-bg-sunken);
}

.ae-diff__seg-btn {
  padding: 3px 9px;
  font-size: 11px;
  font-weight: 500;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
}

.ae-diff__seg-btn--active {
  background: var(--ae-accent-primary-soft, rgba(59, 130, 246, 0.18));
  color: var(--ae-accent-primary, #60a5fa);
  font-weight: 600;
}

.ae-diff__tool-btn {
  padding: 3px 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11px;
  cursor: pointer;
}

.ae-diff__tool-btn:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-default);
}

.ae-diff__tool-btn--active {
  border-color: var(--ae-accent-border, rgba(59, 130, 246, 0.45));
  background: var(--ae-accent-primary-soft, rgba(59, 130, 246, 0.14));
  color: var(--ae-accent-primary, #60a5fa);
}

.ae-diff__empty {
  padding: 24px 14px;
  text-align: center;
  color: var(--ae-text-muted);
  font-size: 12.5px;
  border: 1px dashed var(--ae-border-subtle);
  border-radius: 8px;
}

.ae-diff__files {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.ae-diff--compact .ae-diff__files {
  gap: 6px;
}

.ae-diff__file {
  border: 1px solid var(--ae-border-subtle);
  border-radius: 8px;
  overflow: hidden;
  background: var(--ae-bg-sunken);
}

.ae-diff__file-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 10px;
  padding: 7px 10px;
  background: var(--ae-bg-elevated, var(--ae-bg-surface));
  border-bottom: 1px solid var(--ae-border-subtle);
  cursor: pointer;
  user-select: none;
}

.ae-diff__file--collapsed .ae-diff__file-head {
  border-bottom: none;
}

.ae-diff__file-head:hover {
  background: var(--ae-bg-surface-hover, var(--ae-bg-surface));
}

.ae-diff__file-left {
  display: flex;
  align-items: center;
  gap: 7px;
  min-width: 0;
  flex: 1;
}

.ae-diff__chev {
  color: var(--ae-text-muted);
  flex-shrink: 0;
  transition: transform 150ms ease;
}

.ae-diff__chev--closed {
  transform: rotate(-90deg);
}

.ae-diff__status {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  border-radius: 4px;
  font-size: 10px;
  font-weight: 700;
  flex-shrink: 0;
}

.ae-diff__status--a {
  background: rgba(16, 185, 129, 0.16);
  color: var(--ae-emerald-fg, #34d399);
}

.ae-diff__status--d {
  background: rgba(244, 63, 94, 0.16);
  color: var(--ae-rose-fg, #fb7185);
}

.ae-diff__status--m {
  background: rgba(245, 158, 11, 0.16);
  color: var(--ae-amber-fg, #fbbf24);
}

.ae-diff__status--r {
  background: rgba(59, 130, 246, 0.16);
  color: var(--ae-accent-primary, #60a5fa);
}

.ae-diff__filepath {
  font-size: 12px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.ae-diff__dir {
  color: var(--ae-text-muted);
}

.ae-diff__base {
  color: var(--ae-text-primary);
  font-weight: 600;
}

.ae-diff__file-right {
  display: inline-flex;
  align-items: center;
  gap: 8px;
  flex-shrink: 0;
}

.ae-diff__file-stats {
  display: inline-flex;
  gap: 5px;
  font-size: 11px;
}

.ae-diff__pips {
  display: inline-flex;
  gap: 2px;
}

.ae-diff__pip {
  width: 6px;
  height: 6px;
  border-radius: 1.5px;
}

.ae-diff__pip--add {
  background: var(--ae-emerald-fg, #34d399);
}

.ae-diff__pip--del {
  background: var(--ae-rose-fg, #fb7185);
}

.ae-diff__pip--muted {
  background: var(--ae-border-default, rgba(148, 163, 184, 0.25));
}

.ae-diff__icon-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 24px;
  height: 24px;
  border-radius: 5px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  cursor: pointer;
}

.ae-diff__icon-btn:hover {
  color: var(--ae-text-primary);
  border-color: var(--ae-border-subtle);
  background: var(--ae-bg-sunken);
}

.ae-diff__body {
  min-width: 0;
}

.ae-diff__binary {
  padding: 12px 14px;
  font-size: 11.5px;
  color: var(--ae-text-muted);
}

.ae-diff__scroll {
  overflow-x: auto;
  overflow-y: visible;
}

.ae-diff--compact .ae-diff__scroll {
  max-height: 240px;
  overflow: auto;
}

.ae-diff__table {
  width: 100%;
  border-collapse: collapse;
  font-size: 11.5px;
  line-height: 1.55;
  tab-size: 4;
}

.ae-diff--compact .ae-diff__table {
  font-size: 11px;
  line-height: 1.45;
}

.ae-diff__table--split {
  table-layout: fixed;
}

.ae-diff__table--split .col-ln {
  width: 44px;
}

.ae-diff__table--split .col-sign {
  width: 18px;
}

.ae-diff__table--split .col-code {
  width: calc(50% - 62px);
}

.ae-diff__ln {
  width: 1%;
  min-width: 38px;
  padding: 0 7px;
  text-align: right;
  vertical-align: top;
  user-select: none;
  color: var(--ae-text-muted);
  opacity: 0.72;
  border-right: 1px solid var(--ae-border-subtle);
  font-variant-numeric: tabular-nums;
}

.ae-diff__sign {
  width: 18px;
  min-width: 18px;
  padding: 0 3px;
  text-align: center;
  vertical-align: top;
  user-select: none;
  font-weight: 700;
}

.ae-diff__code {
  padding: 0 10px 0 4px;
  white-space: pre;
  vertical-align: top;
  color: var(--ae-text-primary);
}

.ae-diff--wrap .ae-diff__code {
  white-space: pre-wrap;
  word-break: break-word;
  overflow-wrap: anywhere;
}

.ae-diff__hunk-row {
  background: rgba(56, 189, 248, 0.09);
  border-top: 1px solid var(--ae-border-subtle);
  border-bottom: 1px solid var(--ae-border-subtle);
}

.ae-diff__ln--hunk,
.ae-diff__sign--hunk,
.ae-diff__code--hunk {
  color: var(--ae-cyan-fg, #38bdf8);
  padding-top: 3px;
  padding-bottom: 3px;
  font-size: 11px;
}

.ae-diff__hunk-range {
  font-weight: 600;
}

.ae-diff__hunk-ctx {
  margin-left: 10px;
  color: var(--ae-text-muted);
}

.ae-diff__row--add,
.ae-diff__cell--add {
  background: rgba(16, 185, 129, 0.13);
}

.ae-diff__row--add .ae-diff__sign,
.ae-diff__sign.ae-diff__cell--add {
  color: var(--ae-emerald-fg, #34d399);
}

.ae-diff__row--del,
.ae-diff__cell--del {
  background: rgba(244, 63, 94, 0.13);
}

.ae-diff__row--del .ae-diff__sign,
.ae-diff__sign.ae-diff__cell--del {
  color: var(--ae-rose-fg, #fb7185);
}

.ae-diff__row--note,
.ae-diff__cell--note {
  background: rgba(148, 163, 184, 0.08);
  color: var(--ae-text-muted);
  font-style: italic;
}

.ae-diff__cell--empty {
  background: repeating-linear-gradient(
    -45deg,
    transparent,
    transparent 6px,
    rgba(148, 163, 184, 0.05) 6px,
    rgba(148, 163, 184, 0.05) 12px
  );
}

.ae-diff__split-left {
  border-right: 1px solid var(--ae-border-default, var(--ae-border-subtle));
  overflow: hidden;
  text-overflow: ellipsis;
}

.ae-diff__hl--add {
  background: rgba(16, 185, 129, 0.32);
  border-radius: 2px;
  padding: 0 1px;
}

.ae-diff__hl--del {
  background: rgba(244, 63, 94, 0.32);
  border-radius: 2px;
  padding: 0 1px;
}

.ae-diff__more-note {
  padding: 6px 10px;
  font-size: 11px;
  color: var(--ae-text-muted);
  text-align: center;
  border-radius: 6px;
  background: var(--ae-bg-surface);
  border: 1px solid var(--ae-border-subtle);
}

@media (max-width: 760px) {
  .ae-diff__seg-btn--split,
  .ae-diff__pips {
    display: none;
  }

  .ae-diff__ln {
    min-width: 30px;
    padding: 0 4px;
    font-size: 10.5px;
  }
}
</style>

<script setup lang="ts">
import { computed, nextTick, ref, watch } from 'vue';
import {
  DEFAULT_MARKDOWN_TABLE_TEMPLATE,
  deleteTableColumn,
  deleteTableRow,
  duplicateTableRow,
  findMarkdownTables,
  insertTableColumn,
  insertTableRow,
  moveTableColumn,
  moveTableRow,
  parseEditableTable,
  renderMarkdownTableHtml,
  serializeMarkdownTable,
  setColumnAlignment,
  sortTableByColumn,
  updateTableCell,
  type EditableMarkdownTable,
  type TableAlignment,
} from '@/utils/markdownTables';

const props = defineProps<{
  code: string;
  editing: boolean;
}>();

const emit = defineEmits<{
  (e: 'update:code', value: string): void;
  (e: 'exit-edit'): void;
}>();

const rootEl = ref<HTMLElement | null>(null);
const rawTextareaEl = ref<HTMLTextAreaElement | null>(null);
const rawMode = ref(false);
const activeRow = ref<number>(0);
const activeCol = ref<number>(0);
const sortDir = ref<'asc' | 'desc'>('asc');

// Local table snapshot kept synced with props.code so typing stays flicker-free
const tableModel = ref<EditableMarkdownTable>(parseEditableTable(props.code || DEFAULT_MARKDOWN_TABLE_TEMPLATE));
let lastEmittedRaw = props.code || '';

watch(
  () => props.code,
  (next) => {
    const normalized = next || DEFAULT_MARKDOWN_TABLE_TEMPLATE;
    if (normalized === lastEmittedRaw) return;
    tableModel.value = parseEditableTable(normalized);
    activeCol.value = Math.max(0, Math.min(tableModel.value.headers.length - 1, activeCol.value));
    activeRow.value = Math.max(-1, Math.min(tableModel.value.rows.length - 1, activeRow.value));
  }
);

watch(
  () => props.editing,
  (isEditing) => {
    if (!isEditing) {
      // Reset Raw MD toggle when deselecting / exiting edit so re-opening starts in Visual Editor
      rawMode.value = false;
      return;
    }
    tableModel.value = parseEditableTable(props.code || DEFAULT_MARKDOWN_TABLE_TEMPLATE);
    activeRow.value = tableModel.value.rows.length > 0 ? 0 : -1;
    activeCol.value = 0;
    void nextTick(() => focusCell(activeRow.value, activeCol.value));
  }
);

const renderedHtml = computed(() => {
  const src = (props.code || DEFAULT_MARKDOWN_TABLE_TEMPLATE).trim();
  const found = findMarkdownTables(src);
  if (found.length > 0) {
    return renderMarkdownTableHtml(found[0]);
  }
  const fallback = findMarkdownTables(serializeMarkdownTable(parseEditableTable(src)));
  return fallback.length > 0 ? renderMarkdownTableHtml(fallback[0]) : '';
});

const activeAlignment = computed<TableAlignment>(
  () => tableModel.value.alignments[activeCol.value] ?? null
);

function commitTable(next: EditableMarkdownTable) {
  tableModel.value = next;
  const serialized = serializeMarkdownTable(next);
  lastEmittedRaw = serialized;
  emit('update:code', serialized);
}

function focusCell(row: number, col: number) {
  const host = rootEl.value;
  if (!host) return;
  const clampedCol = Math.max(0, Math.min(tableModel.value.headers.length - 1, col));
  const clampedRow = Math.max(-1, Math.min(tableModel.value.rows.length - 1, row));
  activeRow.value = clampedRow;
  activeCol.value = clampedCol;
  const sel = `textarea[data-cell-row="${clampedRow}"][data-cell-col="${clampedCol}"]`;
  const ta = host.querySelector<HTMLTextAreaElement>(sel);
  if (ta) {
    ta.focus();
    const len = ta.value.length;
    ta.setSelectionRange(len, len);
  }
}

function autoSizeTextarea(el: HTMLTextAreaElement) {
  el.style.height = 'auto';
  el.style.height = `${Math.max(24, el.scrollHeight)}px`;
}

function onCellInput(row: number, col: number, ev: Event) {
  const ta = ev.target as HTMLTextAreaElement;
  autoSizeTextarea(ta);
  activeRow.value = row;
  activeCol.value = col;
  commitTable(updateTableCell(tableModel.value, row, col, ta.value));
}

function onCellFocus(row: number, col: number, ev: FocusEvent) {
  activeRow.value = row;
  activeCol.value = col;
  autoSizeTextarea(ev.target as HTMLTextAreaElement);
}

function onCellKeydown(row: number, col: number, ev: KeyboardEvent) {
  ev.stopPropagation();
  const colCount = tableModel.value.headers.length;
  const rowCount = tableModel.value.rows.length;

  if (ev.key === 'Escape') {
    ev.preventDefault();
    emit('exit-edit');
    return;
  }

  // Alt+Arrows: instant row/column reordering
  if (ev.altKey && !ev.ctrlKey && !ev.metaKey) {
    if (ev.key === 'ArrowUp' && row > 0) {
      ev.preventDefault();
      commitTable(moveTableRow(tableModel.value, row, row - 1));
      void nextTick(() => focusCell(row - 1, col));
      return;
    }
    if (ev.key === 'ArrowDown' && row >= 0 && row < rowCount - 1) {
      ev.preventDefault();
      commitTable(moveTableRow(tableModel.value, row, row + 1));
      void nextTick(() => focusCell(row + 1, col));
      return;
    }
    if (ev.key === 'ArrowLeft' && col > 0) {
      ev.preventDefault();
      commitTable(moveTableColumn(tableModel.value, col, col - 1));
      void nextTick(() => focusCell(row, col - 1));
      return;
    }
    if (ev.key === 'ArrowRight' && col < colCount - 1) {
      ev.preventDefault();
      commitTable(moveTableColumn(tableModel.value, col, col + 1));
      void nextTick(() => focusCell(row, col + 1));
      return;
    }
  }

  // Tab / Shift+Tab cell navigation; Tab on last cell auto-appends a row
  if (ev.key === 'Tab') {
    ev.preventDefault();
    if (!ev.shiftKey) {
      if (col + 1 < colCount) {
        focusCell(row, col + 1);
      } else if (row + 1 < rowCount) {
        focusCell(row + 1, 0);
      } else {
        const nextIdx = tableModel.value.rows.length;
        commitTable(insertTableRow(tableModel.value, nextIdx));
        void nextTick(() => focusCell(nextIdx, 0));
      }
    } else {
      if (col > 0) {
        focusCell(row, col - 1);
      } else if (row > -1) {
        focusCell(row - 1, colCount - 1);
      }
    }
    return;
  }

  // Enter jumps down to same column next row (auto-appends row at bottom)
  if (ev.key === 'Enter' && !ev.shiftKey && !ev.ctrlKey && !ev.metaKey) {
    ev.preventDefault();
    if (row + 1 < rowCount) {
      focusCell(row + 1, col);
    } else {
      const nextIdx = tableModel.value.rows.length;
      commitTable(insertTableRow(tableModel.value, nextIdx));
      void nextTick(() => focusCell(nextIdx, col));
    }
  }
}

function addRowAfterActive() {
  const insertAt = activeRow.value >= 0 ? activeRow.value + 1 : tableModel.value.rows.length;
  commitTable(insertTableRow(tableModel.value, insertAt));
  void nextTick(() => focusCell(insertAt, activeCol.value));
}

function appendRowAtEnd() {
  const insertAt = tableModel.value.rows.length;
  commitTable(insertTableRow(tableModel.value, insertAt));
  void nextTick(() => focusCell(insertAt, 0));
}

function addColAfterActive() {
  const insertAt = Math.min(tableModel.value.headers.length, activeCol.value + 1);
  commitTable(insertTableColumn(tableModel.value, insertAt));
  void nextTick(() => focusCell(-1, insertAt));
}

function appendColAtEnd() {
  const insertAt = tableModel.value.headers.length;
  commitTable(insertTableColumn(tableModel.value, insertAt));
  void nextTick(() => focusCell(-1, insertAt));
}

function removeRow(idx: number) {
  if (idx < 0 || idx >= tableModel.value.rows.length) return;
  commitTable(deleteTableRow(tableModel.value, idx));
  const nextRow = Math.min(idx, tableModel.value.rows.length - 1);
  void nextTick(() => focusCell(nextRow, activeCol.value));
}

function removeActiveCol() {
  if (tableModel.value.headers.length <= 1) return;
  const col = activeCol.value;
  commitTable(deleteTableColumn(tableModel.value, col));
  const nextCol = Math.max(0, Math.min(col, tableModel.value.headers.length - 1));
  void nextTick(() => focusCell(activeRow.value, nextCol));
}

function dupActiveRow() {
  if (activeRow.value < 0) return;
  const idx = activeRow.value;
  commitTable(duplicateTableRow(tableModel.value, idx));
  void nextTick(() => focusCell(idx + 1, activeCol.value));
}

function shiftActiveRow(delta: -1 | 1) {
  if (activeRow.value < 0) return;
  const target = activeRow.value + delta;
  if (target < 0 || target >= tableModel.value.rows.length) return;
  commitTable(moveTableRow(tableModel.value, activeRow.value, target));
  void nextTick(() => focusCell(target, activeCol.value));
}

function setAlign(align: TableAlignment) {
  const nextAlign = activeAlignment.value === align ? null : align;
  commitTable(setColumnAlignment(tableModel.value, activeCol.value, nextAlign));
}

function sortByActiveCol() {
  commitTable(sortTableByColumn(tableModel.value, activeCol.value, sortDir.value));
  sortDir.value = sortDir.value === 'asc' ? 'desc' : 'asc';
}

function toggleRawMode() {
  rawMode.value = !rawMode.value;
  if (rawMode.value) {
    void nextTick(() => rawTextareaEl.value?.focus());
  } else {
    tableModel.value = parseEditableTable(props.code || DEFAULT_MARKDOWN_TABLE_TEMPLATE);
    void nextTick(() => focusCell(activeRow.value, activeCol.value));
  }
}

function onRawInput(ev: Event) {
  const val = (ev.target as HTMLTextAreaElement).value;
  lastEmittedRaw = val;
  emit('update:code', val);
}

function onRawKeydown(ev: KeyboardEvent) {
  ev.stopPropagation();
  if (ev.key === 'Escape') {
    ev.preventDefault();
    emit('exit-edit');
  }
}

function stopCanvasPointer(ev: Event) {
  if (props.editing) {
    ev.stopPropagation();
  }
}
</script>

<template>
  <div
    ref="rootEl"
    class="canvas-table-root"
    :class="{ 'canvas-table-root--editing': editing }"
    @pointerdown="stopCanvasPointer"
    @mousedown="stopCanvasPointer"
    @click="stopCanvasPointer"
    @dblclick="stopCanvasPointer"
    @wheel="stopCanvasPointer"
  >
    <!-- Interactive Visual / Raw Markdown Editor when editing -->
    <template v-if="editing">
      <div class="canvas-table-toolbar">
        <button
          type="button"
          class="ct-btn"
          data-testid="canvas-table-add-row"
          title="Insert row below"
          @click="addRowAfterActive"
        >
          + Row
        </button>
        <button
          type="button"
          class="ct-btn"
          data-testid="canvas-table-add-col"
          title="Insert column right"
          @click="addColAfterActive"
        >
          + Col
        </button>
        <span class="ct-sep" />
        <button
          type="button"
          class="ct-btn ct-btn--icon"
          :class="{ 'ct-btn--active': activeAlignment === 'left' }"
          title="Align column left"
          @click="setAlign('left')"
        >
          L
        </button>
        <button
          type="button"
          class="ct-btn ct-btn--icon"
          :class="{ 'ct-btn--active': activeAlignment === 'center' }"
          title="Align column center"
          @click="setAlign('center')"
        >
          C
        </button>
        <button
          type="button"
          class="ct-btn ct-btn--icon"
          :class="{ 'ct-btn--active': activeAlignment === 'right' }"
          title="Align column right"
          @click="setAlign('right')"
        >
          R
        </button>
        <span class="ct-sep" />
        <button
          type="button"
          class="ct-btn"
          title="Sort rows by active column"
          @click="sortByActiveCol"
        >
          Sort
        </button>
        <button
          type="button"
          class="ct-btn"
          :disabled="activeRow < 0"
          title="Duplicate active row"
          @click="dupActiveRow"
        >
          Dup
        </button>
        <button
          type="button"
          class="ct-btn ct-btn--icon"
          :disabled="activeRow <= 0"
          title="Move row up (Alt+Up)"
          @click="shiftActiveRow(-1)"
        >
          ↑
        </button>
        <button
          type="button"
          class="ct-btn ct-btn--icon"
          :disabled="activeRow < 0 || activeRow >= tableModel.rows.length - 1"
          title="Move row down (Alt+Down)"
          @click="shiftActiveRow(1)"
        >
          ↓
        </button>
        <button
          type="button"
          class="ct-btn ct-btn--danger"
          :disabled="tableModel.headers.length <= 1"
          title="Delete active column"
          @click="removeActiveCol"
        >
          - Col
        </button>
        <span class="ct-spacer" />
        <button
          type="button"
          class="ct-btn"
          data-testid="canvas-table-raw-toggle"
          :class="{ 'ct-btn--active': rawMode }"
          :title="rawMode ? 'Switch back to visual table editor' : 'Edit raw Markdown source'"
          @click="toggleRawMode"
        >
          {{ rawMode ? 'Visual' : 'Raw MD' }}
        </button>
        <button
          type="button"
          class="ct-btn ct-btn--primary"
          data-testid="canvas-table-done"
          title="Finish editing (Esc)"
          @click="emit('exit-edit')"
        >
          Done
        </button>
      </div>

      <textarea
        v-if="rawMode"
        ref="rawTextareaEl"
        class="canvas-table-raw mono"
        data-testid="canvas-table-raw-textarea"
        :value="code"
        spellcheck="false"
        placeholder="| Column 1 | Column 2 |&#10;| --- | --- |&#10;| Value 1 | Value 2 |"
        @input="onRawInput"
        @keydown="onRawKeydown"
      />

      <div v-else class="canvas-table-editor-scroll" data-testid="canvas-table-editor">
        <table class="canvas-table-grid">
          <thead>
            <tr>
              <th
                v-for="(hdr, cIdx) in tableModel.headers"
                :key="'h-' + cIdx"
                :class="{ 'ct-cell--active': activeRow === -1 && activeCol === cIdx }"
              >
                <textarea
                  rows="1"
                  class="ct-input ct-input--header"
                  :style="{ textAlign: tableModel.alignments[cIdx] ?? 'left' }"
                  :data-cell-row="-1"
                  :data-cell-col="cIdx"
                  :value="hdr"
                  placeholder="Header"
                  @input="onCellInput(-1, cIdx, $event)"
                  @focus="onCellFocus(-1, cIdx, $event)"
                  @keydown="onCellKeydown(-1, cIdx, $event)"
                />
              </th>
              <th class="ct-edge-col">
                <button
                  type="button"
                  class="ct-edge-add"
                  title="Append column"
                  @click="appendColAtEnd"
                >
                  +
                </button>
              </th>
            </tr>
          </thead>
          <tbody>
            <tr v-for="(row, rIdx) in tableModel.rows" :key="'r-' + rIdx">
              <td
                v-for="(cell, cIdx) in row"
                :key="'c-' + rIdx + '-' + cIdx"
                :class="{ 'ct-cell--active': activeRow === rIdx && activeCol === cIdx }"
              >
                <textarea
                  rows="1"
                  class="ct-input"
                  :style="{ textAlign: tableModel.alignments[cIdx] ?? 'left' }"
                  :data-cell-row="rIdx"
                  :data-cell-col="cIdx"
                  :value="cell"
                  @input="onCellInput(rIdx, cIdx, $event)"
                  @focus="onCellFocus(rIdx, cIdx, $event)"
                  @keydown="onCellKeydown(rIdx, cIdx, $event)"
                />
              </td>
              <td class="ct-edge-col">
                <button
                  type="button"
                  class="ct-edge-del"
                  title="Delete row"
                  @click="removeRow(rIdx)"
                >
                  ×
                </button>
              </td>
            </tr>
          </tbody>
        </table>
        <button
          type="button"
          class="ct-add-row-strip"
          data-testid="canvas-table-append-row"
          @click="appendRowAtEnd"
        >
          + Add row
        </button>
      </div>
    </template>

    <!-- Formatted GFM Table Preview when unselected / viewing -->
    <div v-else class="canvas-table-preview" data-testid="canvas-table-preview">
      <!-- eslint-disable-next-line vue/no-v-html -->
      <div class="canvas-table-html" v-html="renderedHtml" />
    </div>
  </div>
</template>

<style scoped>
.canvas-table-root {
  flex: 1;
  min-height: 0;
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  user-select: none;
}

.canvas-table-root--editing {
  user-select: text;
}

.canvas-table-preview {
  flex: 1;
  min-height: 0;
  padding: 8px 10px 10px;
  overflow: hidden;
  pointer-events: none;
}

.canvas-table-html :deep(.md-table-scroll) {
  overflow: hidden;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle, rgba(148, 163, 184, 0.2));
}

.canvas-table-html :deep(.md-table) {
  width: 100%;
  border-collapse: collapse;
  font-size: 12px;
  line-height: 1.4;
  color: var(--ae-text-primary);
}

.canvas-table-html :deep(.md-table th) {
  text-align: left;
  font-weight: 650;
  font-size: 11.5px;
  padding: 5px 8px;
  background: var(--ae-bg-elevated, rgba(148, 163, 184, 0.1));
  border-bottom: 1px solid var(--ae-border-subtle, rgba(148, 163, 184, 0.24));
  border-right: 1px solid var(--ae-border-subtle, rgba(148, 163, 184, 0.14));
}

.canvas-table-html :deep(.md-table td) {
  padding: 5px 8px;
  border-bottom: 1px solid var(--ae-border-subtle, rgba(148, 163, 184, 0.14));
  border-right: 1px solid var(--ae-border-subtle, rgba(148, 163, 184, 0.12));
  vertical-align: top;
}

.canvas-table-html :deep(.md-table th:last-child),
.canvas-table-html :deep(.md-table td:last-child) {
  border-right: none;
}

.canvas-table-html :deep(.md-table tbody tr:last-child td) {
  border-bottom: none;
}

.canvas-table-html :deep(.md-table tbody tr:nth-child(even)) {
  background: rgba(148, 163, 184, 0.045);
}

.canvas-table-html :deep(.md-table code) {
  font-family: var(--ae-font-mono);
  font-size: 0.9em;
  padding: 1px 4px;
  border-radius: 4px;
  background: var(--ae-bg-elevated, rgba(148, 163, 184, 0.14));
}

/* Interactive editor chrome */
.canvas-table-toolbar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 3px;
  padding: 5px 7px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated, rgba(148, 163, 184, 0.08));
  flex-shrink: 0;
}

.ct-btn {
  height: 22px;
  padding: 0 7px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-secondary);
  font-size: 10.5px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  transition: background 110ms ease, color 110ms ease, border-color 110ms ease;
}

.ct-btn:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-strong);
}

.ct-btn:disabled {
  opacity: 0.4;
  cursor: default;
}

.ct-btn--icon {
  min-width: 22px;
  padding: 0 5px;
}

.ct-btn--active {
  background: rgba(56, 189, 248, 0.16);
  color: var(--ae-sky-fg, #38bdf8);
  border-color: rgba(56, 189, 248, 0.45);
}

.ct-btn--danger:hover:not(:disabled) {
  background: rgba(244, 63, 94, 0.14);
  color: var(--ae-rose-fg, #f43f5e);
  border-color: rgba(244, 63, 94, 0.4);
}

.ct-btn--primary {
  background: var(--ae-accent, #38bdf8);
  color: #0b1120;
  border-color: transparent;
}

.ct-btn--primary:hover:not(:disabled) {
  background: var(--ae-accent, #38bdf8);
  color: #0b1120;
  filter: brightness(1.08);
}

.ct-sep {
  width: 1px;
  height: 14px;
  background: var(--ae-border-subtle);
  margin: 0 2px;
}

.ct-spacer {
  flex: 1;
}

.canvas-table-editor-scroll {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 6px;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.canvas-table-grid {
  width: 100%;
  border-collapse: collapse;
  table-layout: fixed;
  border: 1px solid var(--ae-border-subtle);
  border-radius: 6px;
}

.canvas-table-grid th,
.canvas-table-grid td {
  border: 1px solid var(--ae-border-subtle);
  padding: 0;
  vertical-align: top;
}

.canvas-table-grid th {
  background: var(--ae-bg-elevated, rgba(148, 163, 184, 0.1));
}

.ct-cell--active {
  box-shadow: inset 0 0 0 1.5px var(--ae-accent, #38bdf8);
  background: rgba(56, 189, 248, 0.06);
}

.ct-input {
  width: 100%;
  min-height: 26px;
  padding: 4px 6px;
  border: none;
  outline: none;
  resize: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-family: inherit;
  font-size: 12px;
  line-height: 1.38;
  display: block;
  overflow: hidden;
}

.ct-input--header {
  font-weight: 650;
  font-size: 11.5px;
}

.ct-edge-col {
  width: 24px;
  text-align: center;
  vertical-align: middle !important;
  background: var(--ae-bg-elevated, rgba(148, 163, 184, 0.06));
}

.ct-edge-add,
.ct-edge-del {
  width: 100%;
  height: 24px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 13px;
  font-weight: 600;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
}

.ct-edge-add:hover {
  color: var(--ae-accent, #38bdf8);
  background: rgba(56, 189, 248, 0.12);
}

.ct-edge-del:hover {
  color: var(--ae-rose-fg, #f43f5e);
  background: rgba(244, 63, 94, 0.12);
}

.ct-add-row-strip {
  width: 100%;
  height: 24px;
  border-radius: 5px;
  border: 1px dashed var(--ae-border-subtle);
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11px;
  font-weight: 600;
  cursor: pointer;
  flex-shrink: 0;
  transition: background 110ms ease, color 110ms ease, border-color 110ms ease;
}

.ct-add-row-strip:hover {
  background: rgba(56, 189, 248, 0.09);
  color: var(--ae-text-primary);
  border-color: var(--ae-accent, #38bdf8);
}

.canvas-table-raw {
  flex: 1;
  min-height: 0;
  width: 100%;
  padding: 8px 10px;
  border: none;
  outline: none;
  resize: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 11.5px;
  line-height: 1.45;
  white-space: pre;
  overflow: auto;
}
</style>

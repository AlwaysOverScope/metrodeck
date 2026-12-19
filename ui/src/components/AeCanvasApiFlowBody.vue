<script setup lang="ts">
import { computed, ref, watch } from 'vue';
import { useSettingsStore } from '@/stores/settings';
import {
  API_FLOW_CALL_KINDS,
  API_FLOW_COLORS,
  API_FLOW_SERVICE_KINDS,
  DEFAULT_API_FLOW_JSON,
  addApiFlowReturnStep,
  addApiFlowService,
  addApiFlowStep,
  buildApiFlowSvg,
  cloneDiagram,
  duplicateApiFlowStep,
  moveApiFlowService,
  moveApiFlowStep,
  parseApiFlowDiagram,
  removeApiFlowService,
  removeApiFlowStep,
  serializeApiFlowDiagram,
  type ApiFlowCallKind,
  type ApiFlowColor,
  type ApiFlowDiagram,
  type ApiFlowServiceKind,
} from '@/utils/apiFlowDiagram';

const props = defineProps<{
  code: string;
  editing: boolean;
}>();

const emit = defineEmits<{
  (e: 'update:code', value: string): void;
  (e: 'exit-edit'): void;
}>();

const settings = useSettingsStore();
const jsonMode = ref(false);
const jsonError = ref<string | null>(null);
const diagram = ref<ApiFlowDiagram>(parseApiFlowDiagram(props.code || DEFAULT_API_FLOW_JSON));
let lastEmitted = props.code || '';

const themeMode = computed<'dark' | 'light'>(() =>
  settings.theme === 'light' ? 'light' : 'dark'
);

watch(
  () => props.code,
  (next) => {
    const raw = next || DEFAULT_API_FLOW_JSON;
    if (raw === lastEmitted) return;
    diagram.value = parseApiFlowDiagram(raw);
    jsonError.value = null;
  }
);

watch(
  () => props.editing,
  (isEditing) => {
    if (!isEditing) {
      jsonMode.value = false;
      jsonError.value = null;
      return;
    }
    diagram.value = parseApiFlowDiagram(props.code || DEFAULT_API_FLOW_JSON);
  }
);

const COLOR_DOT_HEX: Record<ApiFlowColor, string> = {
  sky: '#38BDF8',
  violet: '#A78BFA',
  emerald: '#34D399',
  amber: '#FBBF24',
  rose: '#FB7185',
  slate: '#94A3B8',
};

const METHOD_PRESETS = [
  'GET',
  'POST',
  'PUT',
  'PATCH',
  'DELETE',
  'gRPC',
  'SQL',
  'EVENT',
  'WS',
  '200 OK',
  '201 Created',
  '401 Unauthorized',
  '500 Error',
];

const svgMarkup = computed(
  () => buildApiFlowSvg(diagram.value, { theme: themeMode.value, transparentBg: true }).svg
);

function commit(next: ApiFlowDiagram) {
  diagram.value = next;
  const serialized = serializeApiFlowDiagram(next);
  lastEmitted = serialized;
  jsonError.value = null;
  emit('update:code', serialized);
}

function updateTitle(ev: Event) {
  const next = cloneDiagram(diagram.value);
  next.title = (ev.target as HTMLInputElement).value;
  commit(next);
}

function onAddService() {
  commit(addApiFlowService(diagram.value));
}

function onRemoveService(id: string) {
  commit(removeApiFlowService(diagram.value, id));
}

function onMoveService(idx: number, delta: -1 | 1) {
  commit(moveApiFlowService(diagram.value, idx, idx + delta));
}

function updateServiceField(
  idx: number,
  field: 'name' | 'subtitle' | 'kind',
  value: string
) {
  const next = cloneDiagram(diagram.value);
  const svc = next.services[idx];
  if (!svc) return;
  if (field === 'kind') {
    svc.kind = value as ApiFlowServiceKind;
  } else if (field === 'subtitle') {
    svc.subtitle = value.trim() || undefined;
  } else {
    svc.name = value;
  }
  commit(next);
}

function cycleServiceColor(idx: number) {
  const next = cloneDiagram(diagram.value);
  const svc = next.services[idx];
  if (!svc) return;
  const curIdx = API_FLOW_COLORS.indexOf(svc.color ?? 'sky');
  svc.color = API_FLOW_COLORS[(curIdx + 1) % API_FLOW_COLORS.length];
  commit(next);
}

function onAddStep() {
  commit(addApiFlowStep(diagram.value));
}

function onAddReturnStep() {
  commit(addApiFlowReturnStep(diagram.value));
}

function onRemoveStep(idx: number) {
  commit(removeApiFlowStep(diagram.value, idx));
}

function onDuplicateStep(idx: number) {
  commit(duplicateApiFlowStep(diagram.value, idx));
}

function onMoveStep(idx: number, delta: -1 | 1) {
  commit(moveApiFlowStep(diagram.value, idx, idx + delta));
}

function updateStepField(
  idx: number,
  field: 'from' | 'to' | 'method' | 'label' | 'kind' | 'latency' | 'group',
  value: string
) {
  const next = cloneDiagram(diagram.value);
  const st = next.steps[idx];
  if (!st) return;
  if (field === 'kind') {
    st.kind = value as ApiFlowCallKind;
  } else if (field === 'from' || field === 'to' || field === 'label') {
    st[field] = value;
  } else {
    st[field] = value.trim() || undefined;
  }
  commit(next);
}

function onRawJsonInput(ev: Event) {
  const raw = (ev.target as HTMLTextAreaElement).value;
  lastEmitted = raw;
  emit('update:code', raw);
  try {
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || !Array.isArray(parsed.services)) {
      jsonError.value = 'JSON must include a "services" array';
      return;
    }
    diagram.value = parseApiFlowDiagram(parsed);
    jsonError.value = null;
  } catch (err) {
    jsonError.value = err instanceof Error ? err.message : 'Invalid JSON';
  }
}

function stopCanvasEvent(ev: Event) {
  if (props.editing) {
    ev.stopPropagation();
  }
}

function onEditorKeydown(ev: KeyboardEvent) {
  if (!props.editing) return;
  ev.stopPropagation();
  if (ev.key === 'Escape') {
    ev.preventDefault();
    emit('exit-edit');
  }
}
</script>

<template>
  <div
    class="apiflow-root"
    :class="{ 'apiflow-root--editing': editing }"
    @pointerdown="stopCanvasEvent"
    @mousedown="stopCanvasEvent"
    @click="stopCanvasEvent"
    @dblclick="stopCanvasEvent"
    @wheel="stopCanvasEvent"
    @keydown="onEditorKeydown"
  >
    <template v-if="editing">
      <div class="apiflow-toolbar">
        <input
          type="text"
          class="af-title-input"
          data-testid="apiflow-title-input"
          :value="diagram.title || ''"
          placeholder="API Flow Title"
          @input="updateTitle"
        />
        <button
          type="button"
          class="af-btn"
          data-testid="apiflow-add-service"
          title="Add vertical API service lane"
          @click="onAddService"
        >
          + Service
        </button>
        <button
          type="button"
          class="af-btn"
          data-testid="apiflow-add-step"
          title="Append next API call step"
          @click="onAddStep"
        >
          + Step
        </button>
        <button
          type="button"
          class="af-btn"
          data-testid="apiflow-add-return"
          title="Append dashed return arrow reversing previous call"
          @click="onAddReturnStep"
        >
          + Return
        </button>
        <span class="af-spacer" />
        <button
          type="button"
          class="af-btn"
          data-testid="apiflow-json-toggle"
          :class="{ 'af-btn--active': jsonMode }"
          title="Toggle JSON spec view (also editable via MCP)"
          @click="jsonMode = !jsonMode"
        >
          {{ jsonMode ? 'Builder' : 'JSON' }}
        </button>
        <button
          type="button"
          class="af-btn af-btn--primary"
          data-testid="apiflow-done"
          title="Finish editing (Esc)"
          @click="emit('exit-edit')"
        >
          Done
        </button>
      </div>

      <!-- Raw JSON Editor -->
      <div v-if="jsonMode" class="apiflow-json-wrap">
        <div v-if="jsonError" class="apiflow-json-err mono">{{ jsonError }}</div>
        <textarea
          class="apiflow-json-ta mono"
          data-testid="apiflow-json-textarea"
          :value="code"
          spellcheck="false"
          @input="onRawJsonInput"
        />
      </div>

      <!-- Interactive Visual Builder + Live Vector Preview -->
      <div v-else class="apiflow-builder" data-testid="apiflow-editor">
        <!-- Services (Vertical Lanes) -->
        <div class="af-section">
          <div class="af-section-head">
            <span class="af-section-label mono">Services (vertical lanes)</span>
            <span class="af-section-count mono">{{ diagram.services.length }}</span>
          </div>
          <div class="af-services-strip">
            <div
              v-for="(svc, sIdx) in diagram.services"
              :key="svc.id"
              class="af-svc-chip"
              :data-testid="`apiflow-service-${sIdx}`"
            >
              <button
                type="button"
                class="af-color-dot"
                :style="{ background: COLOR_DOT_HEX[svc.color ?? 'sky'] }"
                title="Cycle accent color"
                @click="cycleServiceColor(sIdx)"
              />
              <input
                type="text"
                class="af-input af-input--svc"
                :value="svc.name"
                placeholder="Service"
                @input="updateServiceField(sIdx, 'name', ($event.target as HTMLInputElement).value)"
              />
              <input
                type="text"
                class="af-input af-input--sub mono"
                :value="svc.subtitle || ''"
                placeholder="sub"
                title="Optional subtitle (e.g. :443, gRPC, Primary)"
                @input="updateServiceField(sIdx, 'subtitle', ($event.target as HTMLInputElement).value)"
              />
              <select
                class="af-select af-select--kind"
                :value="svc.kind ?? 'service'"
                title="Service icon kind"
                @change="updateServiceField(sIdx, 'kind', ($event.target as HTMLSelectElement).value)"
              >
                <option v-for="k in API_FLOW_SERVICE_KINDS" :key="k" :value="k">
                  {{ k }}
                </option>
              </select>
              <button
                type="button"
                class="af-mini-btn"
                :disabled="sIdx === 0"
                title="Move lane left"
                @click="onMoveService(sIdx, -1)"
              >
                ←
              </button>
              <button
                type="button"
                class="af-mini-btn"
                :disabled="sIdx === diagram.services.length - 1"
                title="Move lane right"
                @click="onMoveService(sIdx, 1)"
              >
                →
              </button>
              <button
                type="button"
                class="af-mini-btn af-mini-btn--danger"
                :disabled="diagram.services.length <= 1"
                title="Remove service lane"
                @click="onRemoveService(svc.id)"
              >
                ×
              </button>
            </div>
          </div>
        </div>

        <!-- Call-Stack Steps (Top -> Bottom) -->
        <div class="af-section af-section--steps">
          <div class="af-section-head">
            <span class="af-section-label mono">Call Stack (top → bottom)</span>
            <span class="af-section-count mono">{{ diagram.steps.length }}</span>
          </div>
          <div class="af-steps-list">
            <div
              v-for="(st, idx) in diagram.steps"
              :key="st.id + '-' + idx"
              class="af-step-row"
              :data-testid="`apiflow-step-${idx}`"
            >
              <span class="af-step-num mono">{{ idx + 1 }}</span>
              <select
                class="af-select af-select--lane"
                :value="st.from"
                title="Caller service"
                @change="updateStepField(idx, 'from', ($event.target as HTMLSelectElement).value)"
              >
                <option v-for="svc in diagram.services" :key="svc.id" :value="svc.id">
                  {{ svc.name }}
                </option>
              </select>
              <span class="af-arrow-glyph">→</span>
              <select
                class="af-select af-select--lane"
                :value="st.to"
                title="Target service"
                @change="updateStepField(idx, 'to', ($event.target as HTMLSelectElement).value)"
              >
                <option v-for="svc in diagram.services" :key="svc.id" :value="svc.id">
                  {{ svc.name }}
                </option>
              </select>
              <input
                type="text"
                class="af-input af-input--method mono"
                list="apiflow-method-presets"
                :value="st.method || ''"
                placeholder="POST"
                title="HTTP / gRPC / status badge"
                @input="updateStepField(idx, 'method', ($event.target as HTMLInputElement).value)"
              />
              <input
                type="text"
                class="af-input af-input--label"
                :value="st.label"
                placeholder="/v1/endpoint or action"
                @input="updateStepField(idx, 'label', ($event.target as HTMLInputElement).value)"
              />
              <select
                class="af-select af-select--callkind"
                :value="st.kind ?? 'request'"
                title="Arrow style"
                @change="updateStepField(idx, 'kind', ($event.target as HTMLSelectElement).value)"
              >
                <option v-for="ck in API_FLOW_CALL_KINDS" :key="ck" :value="ck">
                  {{ ck }}
                </option>
              </select>
              <input
                type="text"
                class="af-input af-input--lat mono"
                :value="st.latency || ''"
                placeholder="12ms"
                title="Optional latency badge"
                @input="updateStepField(idx, 'latency', ($event.target as HTMLInputElement).value)"
              />
              <button
                type="button"
                class="af-mini-btn"
                :disabled="idx === 0"
                title="Move step up"
                @click="onMoveStep(idx, -1)"
              >
                ↑
              </button>
              <button
                type="button"
                class="af-mini-btn"
                :disabled="idx === diagram.steps.length - 1"
                title="Move step down"
                @click="onMoveStep(idx, 1)"
              >
                ↓
              </button>
              <button
                type="button"
                class="af-mini-btn"
                title="Duplicate step"
                @click="onDuplicateStep(idx)"
              >
                +
              </button>
              <button
                type="button"
                class="af-mini-btn af-mini-btn--danger"
                title="Delete step"
                @click="onRemoveStep(idx)"
              >
                ×
              </button>
            </div>
          </div>
          <datalist id="apiflow-method-presets">
            <option v-for="m in METHOD_PRESETS" :key="m" :value="m" />
          </datalist>
        </div>

        <!-- Live Vector Diagram Preview -->
        <div class="af-live-preview">
          <!-- eslint-disable-next-line vue/no-v-html -->
          <div class="apiflow-svg-host" v-html="svgMarkup" />
        </div>
      </div>
    </template>

    <!-- View Mode: Crisp Vector API Flow Diagram -->
    <div v-else class="apiflow-view" data-testid="apiflow-preview">
      <!-- eslint-disable-next-line vue/no-v-html -->
      <div class="apiflow-svg-host" v-html="svgMarkup" />
    </div>
  </div>
</template>

<style scoped>
.apiflow-root {
  flex: 1;
  min-height: 0;
  width: 100%;
  height: 100%;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  user-select: none;
}

.apiflow-root--editing {
  user-select: text;
}

.apiflow-view {
  flex: 1;
  min-height: 0;
  width: 100%;
  height: 100%;
  padding: 6px 8px;
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  pointer-events: none;
}

.apiflow-svg-host {
  width: 100%;
  height: 100%;
  display: flex;
  align-items: center;
  justify-content: center;
}

.apiflow-svg-host :deep(svg) {
  width: 100%;
  height: 100%;
  max-width: 100%;
  max-height: 100%;
  display: block;
}

.apiflow-toolbar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
  padding: 5px 8px;
  border-bottom: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  flex-shrink: 0;
}

.af-title-input {
  height: 22px;
  min-width: 120px;
  max-width: 190px;
  padding: 0 7px;
  border-radius: 5px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
  color: var(--ae-text-primary);
  font-size: 11px;
  font-weight: 600;
  outline: none;
}

.af-title-input:focus {
  border-color: var(--ae-accent, #38bdf8);
}

.af-btn {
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
}

.af-btn:hover {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
  border-color: var(--ae-border-strong);
}

.af-btn--active {
  background: rgba(56, 189, 248, 0.16);
  color: var(--ae-sky-fg, #38bdf8);
  border-color: rgba(56, 189, 248, 0.45);
}

.af-btn--primary {
  background: var(--ae-accent, #38bdf8);
  color: #0b1120;
  border-color: transparent;
}

.af-spacer {
  flex: 1;
}

.apiflow-builder {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 7px 8px;
  display: flex;
  flex-direction: column;
  gap: 8px;
}

.af-section {
  display: flex;
  flex-direction: column;
  gap: 4px;
}

.af-section-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 10px;
  font-weight: 700;
  text-transform: uppercase;
  letter-spacing: 0.04em;
  color: var(--ae-text-muted);
}

.af-services-strip {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
}

.af-svc-chip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 3px 5px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
}

.af-color-dot {
  width: 10px;
  height: 10px;
  border-radius: 999px;
  border: none;
  cursor: pointer;
  flex-shrink: 0;
}

.af-input,
.af-select {
  height: 21px;
  padding: 0 5px;
  border-radius: 4px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-canvas, var(--ae-bg-elevated));
  color: var(--ae-text-primary);
  font-size: 11px;
  outline: none;
}

.af-input:focus,
.af-select:focus {
  border-color: var(--ae-accent, #38bdf8);
}

.af-input--svc {
  width: 92px;
  font-weight: 600;
}

.af-input--sub {
  width: 52px;
  font-size: 10px;
}

.af-select--kind {
  width: 68px;
  font-size: 10px;
}

.af-steps-list {
  display: flex;
  flex-direction: column;
  gap: 3px;
}

.af-step-row {
  display: flex;
  align-items: center;
  gap: 3px;
  padding: 3px 5px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-surface);
}

.af-step-num {
  width: 18px;
  text-align: center;
  font-size: 10px;
  font-weight: 700;
  color: var(--ae-text-muted);
  flex-shrink: 0;
}

.af-select--lane {
  width: 90px;
  font-size: 10.5px;
}

.af-arrow-glyph {
  font-size: 11px;
  color: var(--ae-text-muted);
}

.af-input--method {
  width: 64px;
  font-size: 10px;
  font-weight: 600;
}

.af-input--label {
  flex: 1;
  min-width: 90px;
}

.af-select--callkind {
  width: 68px;
  font-size: 10px;
}

.af-input--lat {
  width: 48px;
  font-size: 10px;
}

.af-mini-btn {
  width: 19px;
  height: 19px;
  padding: 0;
  border-radius: 4px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  font-size: 11px;
  cursor: pointer;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  flex-shrink: 0;
}

.af-mini-btn:hover:not(:disabled) {
  background: var(--ae-bg-hover);
  color: var(--ae-text-primary);
}

.af-mini-btn:disabled {
  opacity: 0.35;
  cursor: default;
}

.af-mini-btn--danger:hover:not(:disabled) {
  color: var(--ae-rose-fg, #f43f5e);
  background: rgba(244, 63, 94, 0.14);
}

.af-live-preview {
  min-height: 150px;
  max-height: 260px;
  padding: 6px;
  border-radius: 8px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-sunken, var(--ae-bg-surface));
  display: flex;
  align-items: center;
  justify-content: center;
  overflow: hidden;
  flex-shrink: 0;
}

.apiflow-json-wrap {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
}

.apiflow-json-err {
  padding: 4px 8px;
  font-size: 10.5px;
  color: var(--ae-rose-fg, #f43f5e);
  background: rgba(244, 63, 94, 0.1);
  border-bottom: 1px solid rgba(244, 63, 94, 0.25);
}

.apiflow-json-ta {
  flex: 1;
  min-height: 0;
  width: 100%;
  padding: 8px 10px;
  border: none;
  outline: none;
  resize: none;
  background: transparent;
  color: var(--ae-text-primary);
  font-size: 11px;
  line-height: 1.45;
  white-space: pre;
  overflow: auto;
}
</style>

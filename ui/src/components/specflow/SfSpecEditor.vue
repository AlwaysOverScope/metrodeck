<script setup lang="ts">
import { computed, ref } from 'vue';
import type { DispatchSelectionMode } from '@/components/AeCanvasBoard.vue';
import AeObsidianEditor from '@/components/AeObsidianEditor.vue';
import SfStatusIcon from './SfStatusIcon.vue';
import {
  doesCommentMatchBlock,
  isCommentAttachedToDoc,
} from '@/stores/specflow';
import { useAppStore } from '@/stores/app';
import {
  copyTextWithToast,
  openContextMenu,
  type ContextMenuItem,
} from '@/composables/useContextMenu';
import type { SpecFlowCommentCard } from '@/types/specflow';
import type { MarkdownBlock } from '@/utils/markdown';
import { parseBlockMeta } from '@/utils/obsidianEditor';

const props = withDefaults(
  defineProps<{
    title: string;
    subtitle?: string;
    placeholder?: string;
    docKey?: string;
    modelValue: string;
    rawSourceMode: boolean;
    comments: SpecFlowCommentCard[];
    activeCommentId: string | null;
    commentsEnabled?: boolean;
    isContextView?: boolean;
  }>(),
  {
    subtitle: '',
    placeholder: '',
    docKey: '',
    commentsEnabled: true,
    isContextView: false,
  }
);

const emit = defineEmits<{
  (e: 'update:modelValue', val: string): void;
  (e: 'select-comment', commentId: string | null): void;
  (e: 'open-comment-fullscreen', commentId: string): void;
  (e: 'create-comment', payload: { text: string; quoteExact?: string | null; lineHint?: number | null }): void;
  (e: 'reply-comment', payload: { commentId: string; text: string }): void;
  (e: 'close-comment-manual', commentId: string): void;
  (e: 'send-bottom-prompt', text: string): void;
  (e: 'open-wikilink', targetName: string): void;
  (e: 'toggle-raw-mode'): void;
  (e: 'open-history'): void;
  (e: 'toggle-context'): void;
  (e: 'run-explore'): void;
  (
    e: 'dispatch-selection',
    payload: {
      excerpt: string;
      preferredRuntime?: 'claude' | 'agy' | 'codex';
      mode?: DispatchSelectionMode;
    }
  ): void;
}>();

const app = useAppStore();

const editorRef = ref<InstanceType<typeof AeObsidianEditor> | null>(null);
const commentReplyDrafts = ref<Record<string, string>>({});
const newCommentDraft = ref<{ quoteExact: string | null; lineHint: number | null; text: string } | null>(null);
const openCommentMenuId = ref<string | null>(null);
const bottomPrompt = ref('');

const openComments = computed(() =>
  props.commentsEnabled ? props.comments.filter((c) => !c.resolved) : []
);

function findCommentForBlock(block: MarkdownBlock): SpecFlowCommentCard | null {
  if (!props.commentsEnabled || !block.text.trim()) return null;
  return openComments.value.find((c) => doesCommentMatchBlock(c, block.text, block.startLine)) ?? null;
}

function blockHighlightClass(block: MarkdownBlock): Record<string, boolean> {
  const cm = findCommentForBlock(block);
  return {
    'sf-live-block': true,
    'sf-live-block--has-cm': Boolean(cm),
    'sf-live-block--active-cm': Boolean(cm && props.activeCommentId === cm.id),
  };
}

function handleBlockClick(payload: { block: MarkdownBlock; idx: number }) {
  const cm = findCommentForBlock(payload.block);
  if (cm) emit('select-comment', cm.id);
}

function handleSurfaceClick(ev: MouseEvent) {
  const target = ev.target as HTMLElement | null;
  // Ignore detached targets (e.g. Live Preview decorations swapped on mousedown inside the editor)
  // and any click that originated inside the editor or interactive controls.
  if (
    !target ||
    !target.isConnected ||
    target.closest('.ae-ed-doc, .cm-editor, button, input, select, textarea, a')
  ) {
    return;
  }
  editorRef.value?.blurBlock();
}

function openDraftComment(block: MarkdownBlock | null) {
  if (block) {
    const existing = findCommentForBlock(block);
    if (existing) {
      emit('select-comment', existing.id);
      return;
    }
    const clean = parseBlockMeta(block).inner.replace(/[`*]/g, '').trim();
    newCommentDraft.value = {
      quoteExact: clean.slice(0, 80) || null,
      lineHint: block.startLine,
      text: '',
    };
  } else {
    newCommentDraft.value = { quoteExact: null, lineHint: null, text: '' };
  }
}

function submitNewComment() {
  if (!newCommentDraft.value) return;
  const text = newCommentDraft.value.text.trim();
  if (!text) return;
  emit('create-comment', {
    text,
    quoteExact: newCommentDraft.value.quoteExact,
    lineHint: newCommentDraft.value.lineHint,
  });
  newCommentDraft.value = null;
}

function submitReply(commentId: string) {
  const text = (commentReplyDrafts.value[commentId] || '').trim();
  if (!text) return;
  commentReplyDrafts.value[commentId] = '';
  emit('reply-comment', { commentId, text });
}

function submitBottomPrompt() {
  const text = bottomPrompt.value.trim();
  if (!text) return;
  bottomPrompt.value = '';
  emit('send-bottom-prompt', text);
}

function insertInlineCanvas() {
  editorRef.value?.insertInlineCanvas();
}

function insertMermaidDiagram() {
  editorRef.value?.insertMermaidDiagram();
}

function insertMarkdownTable() {
  editorRef.value?.insertMarkdownTable();
}

function openEditorContextMenu(ev: MouseEvent) {
  // Shift+Right-click preserves native browser menu (spellcheck / inspect).
  if (ev.shiftKey) return;
  const target = ev.target as HTMLElement | null;
  if (
    target?.closest(
      '.board-stage, .ae-ed-canvas-card, .sf-cm-card, .sf-cm-rail, .sf-bottom-bar, input'
    )
  ) {
    return;
  }

  const selectedText = editorRef.value?.getSelectedText() || '';
  const items: ContextMenuItem[] = [];

  if (selectedText) {
    if (props.commentsEnabled) {
      items.push({
        id: 'sf-ed-comment-selection',
        label: 'Comment on Selection',
        icon: 'quote',
        action: () => {
          newCommentDraft.value = {
            quoteExact: selectedText.slice(0, 80),
            lineHint: null,
            text: '',
          };
        },
      });
    }
    items.push(
      {
        id: 'sf-ed-dispatch-selection',
        label: 'Send Selection to Agent',
        icon: 'chat',
        action: () => {
          emit('dispatch-selection', { excerpt: selectedText, mode: 'modal' });
        },
      },
      {
        id: 'sf-ed-copy-selection',
        label: 'Copy Selection',
        icon: 'copy',
        action: () => copyTextWithToast(selectedText, 'selection', app.addToast),
      }
    );
  }

  if (props.commentsEnabled) {
    items.push({
      id: 'sf-ed-new-comment',
      label: 'New Comment Card',
      icon: 'chat',
      separatorBefore: items.length > 0,
      action: () => openDraftComment(null),
    });
  }

  items.push(
    {
      id: 'sf-ed-insert-canvas',
      label: 'Insert Inline Canvas',
      icon: 'plus',
      separatorBefore: items.length > 0,
      action: () => insertInlineCanvas(),
    },
    {
      id: 'sf-ed-insert-mermaid',
      label: 'Insert Mermaid Diagram',
      icon: 'plus',
      action: () => insertMermaidDiagram(),
    },
    {
      id: 'sf-ed-insert-table',
      label: 'Insert Markdown Table',
      icon: 'plus',
      action: () => insertMarkdownTable(),
    },
    {
      id: 'sf-ed-insert-heading',
      label: 'Insert Heading (H2)',
      icon: 'edit',
      action: () => editorRef.value?.insertMarkdownHelper('h2'),
    },
    {
      id: 'sf-ed-insert-task',
      label: 'Insert Checklist Item',
      icon: 'check',
      action: () => editorRef.value?.insertMarkdownHelper('task'),
    },
    {
      id: 'sf-ed-toggle-raw',
      label: props.rawSourceMode ? 'Switch to Live Editor' : 'View Raw Markdown',
      icon: 'code',
      separatorBefore: true,
      action: () => emit('toggle-raw-mode'),
    },
    {
      id: 'sf-ed-history',
      label: 'Version History',
      icon: 'info',
      action: () => emit('open-history'),
    },
    {
      id: 'sf-ed-toggle-context',
      label: props.isContextView ? 'Back to Spec Note' : 'Open Twin .context',
      icon: 'split',
      action: () => emit('toggle-context'),
    },
    {
      id: 'sf-ed-explore',
      label: 'Explore Spec with Agents',
      icon: 'play',
      action: () => emit('run-explore'),
    }
  );

  openContextMenu(ev, {
    title: props.title || 'Spec Editor',
    subtitle: selectedText ? `${selectedText.length} chars selected · Shift+Right-click for browser menu` : 'Shift+Right-click for browser menu',
    items,
  });
}

function openCommentContextMenu(ev: MouseEvent, cm: SpecFlowCommentCard) {
  const threadText = cm.messages.map((m) => `${m.role === 'user' ? 'User' : cm.agent_name}: ${m.text}`).join('\n');
  const items: ContextMenuItem[] = [
    {
      id: 'sf-cm-focus',
      label: 'Focus Anchor in Spec',
      icon: 'open',
      action: () => emit('select-comment', cm.id),
    },
    {
      id: 'sf-cm-fullscreen',
      label: 'Expand Full-Screen Chat',
      icon: 'external',
      action: () => emit('open-comment-fullscreen', cm.id),
    },
  ];
  if (cm.anchor.quote_exact) {
    items.push({
      id: 'sf-cm-copy-quote',
      label: 'Copy Anchored Quote',
      icon: 'quote',
      separatorBefore: true,
      action: () => copyTextWithToast(cm.anchor.quote_exact || '', 'quote', app.addToast),
    });
  }
  items.push(
    {
      id: 'sf-cm-copy-thread',
      label: 'Copy Comment Thread',
      icon: 'copy',
      separatorBefore: !cm.anchor.quote_exact,
      action: () => copyTextWithToast(threadText, 'comment thread', app.addToast),
    },
    {
      id: 'sf-cm-close',
      label: 'Close Card Manually',
      icon: 'close',
      danger: true,
      separatorBefore: true,
      action: () => emit('close-comment-manual', cm.id),
    }
  );
  openContextMenu(ev, {
    title: cm.agent_name,
    subtitle: cm.anchor.quote_exact ? `"${cm.anchor_label}"` : 'General note',
    items,
  });
}

defineExpose({
  openGeneralComment: () => openDraftComment(null),
  insertInlineCanvas,
  insertMermaidDiagram,
  insertMarkdownTable,
});
</script>

<template>
  <section class="sf-editor-pane" @click="handleSurfaceClick" @contextmenu="openEditorContextMenu">
    <div
      class="sf-notepad-grid"
      :class="{ 'sf-notepad-grid--centered': openComments.length === 0 && !newCommentDraft }"
    >
      <div class="sf-notepad-col">
        <div class="sf-doc-title">{{ title }}</div>
        <div v-if="subtitle" class="sf-doc-subtitle">{{ subtitle }}</div>

        <AeObsidianEditor
          ref="editorRef"
          :model-value="modelValue"
          :raw-source-mode="rawSourceMode"
          :placeholder="placeholder"
          :doc-key="docKey || title"
          :block-class="blockHighlightClass"
          @update:model-value="emit('update:modelValue', $event)"
          @block-click="handleBlockClick"
          @open-wikilink="emit('open-wikilink', $event)"
          @dispatch-selection="emit('dispatch-selection', $event)"
        >
          <template #block-gutter="{ block }">
            <button
              v-if="commentsEnabled && block.text.trim() && parseBlockMeta(block).kind !== 'canvas'"
              type="button"
              class="sf-cm-trigger"
              :title="findCommentForBlock(block) ? 'Focus comment card' : 'Open comment card on this line'"
              @click.stop="openDraftComment(block)"
            >
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                <path
                  d="M3 3.5h10a1 1 0 0 1 1 1v6.2a1 1 0 0 1-1 1H6.6L3.6 14v-2.3H3a1 1 0 0 1-1-1V4.5a1 1 0 0 1 1-1Z"
                  stroke="currentColor"
                  stroke-width="1.35"
                  stroke-linejoin="round"
                />
              </svg>
            </button>
          </template>
        </AeObsidianEditor>

        <div class="sf-bottom-bar">
          <div class="sf-prompt-pill">
            <input
              v-model="bottomPrompt"
              placeholder="Ask or dispatch (use @agent to override Auto-Router)…"
              @keydown.enter.prevent="submitBottomPrompt"
            />
            <button
              type="button"
              class="sf-canvas-insert-btn"
              title="Insert inline canvas (/canvas)"
              @click="insertInlineCanvas"
            >
              <svg viewBox="0 0 16 16" width="13" height="13" fill="none" aria-hidden="true">
                <rect x="2" y="2.5" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
                <rect x="9" y="9" width="5" height="4.5" rx="1.2" stroke="currentColor" stroke-width="1.35" />
                <path d="M7 4.75h2.2a1.8 1.8 0 0 1 1.8 1.8V9" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" />
              </svg>
              <span>+ Canvas</span>
            </button>
            <button type="button" class="sf-send-btn" @click="submitBottomPrompt">Send</button>
          </div>
        </div>
      </div>

      <!-- Google Docs-Style Agent-Owned Right Margin Comment Cards -->
      <aside
        v-if="commentsEnabled && (openComments.length > 0 || newCommentDraft)"
        class="sf-cm-rail"
        @click.stop
      >
        <div class="sf-cm-rail-head">
          <span class="mono">Comments ({{ openComments.length }})</span>
          <button type="button" class="sf-text-link" @click="openDraftComment(null)">+ New</button>
        </div>

        <div v-if="newCommentDraft" class="sf-cm-card sf-cm-card--active">
          <div class="sf-cm-anchor">
            {{ newCommentDraft.quoteExact ? `"${newCommentDraft.quoteExact}"` : 'General note' }}
          </div>
          <textarea
            v-model="newCommentDraft.text"
            class="sf-cm-new-input"
            rows="2"
            placeholder="Ask or note something for the auto-routed agent…"
            @keydown.enter.exact.prevent="submitNewComment"
            @keydown.escape="newCommentDraft = null"
          />
          <div class="sf-cm-draft-actions">
            <button type="button" class="sf-mini-btn" @click="newCommentDraft = null">Cancel</button>
            <button type="button" class="sf-mini-btn sf-mini-btn--primary" @click="submitNewComment">Post</button>
          </div>
        </div>

        <div
          v-for="cm in openComments"
          :key="cm.id"
          class="sf-cm-card"
          :class="{
            'sf-cm-card--needs': cm.needs_user,
            'sf-cm-card--active': activeCommentId === cm.id,
          }"
          @click="emit('select-comment', cm.id)"
          @contextmenu.prevent.stop="openCommentContextMenu($event, cm)"
        >
          <div class="sf-cm-head">
            <div class="sf-cm-head-l">
              <SfStatusIcon
                :status="cm.needs_user ? 'needs_input' : cm.agent_state === 'acting' || cm.agent_state === 'deciding' ? 'chewing' : 'ready_review'"
                :size="13"
              />
              <strong class="sf-cm-author">{{ cm.agent_name }}</strong>
              <span v-if="cm.machine" class="sf-cm-chip mono">{{ cm.machine.slice(0, 10) }}</span>
            </div>
            <div class="sf-cm-head-r">
              <button
                type="button"
                class="sf-icon-btn"
                title="Expand to full-screen chat with this agent"
                @click.stop="emit('open-comment-fullscreen', cm.id)"
              >
                <svg viewBox="0 0 16 16" width="13" height="13" fill="none">
                  <path
                    d="M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5 9.2 6.8M2.5 13.5l4.3-4.3"
                    stroke="currentColor"
                    stroke-width="1.4"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  />
                </svg>
              </button>
              <div class="sf-cm-more-wrap">
                <button
                  type="button"
                  class="sf-icon-btn"
                  title="Card actions"
                  @click.stop="openCommentMenuId = openCommentMenuId === cm.id ? null : cm.id"
                >
                  ···
                </button>
                <div v-if="openCommentMenuId === cm.id" class="sf-cm-menu" @click.stop>
                  <button
                    type="button"
                    class="sf-cm-menu-item"
                    @click="openCommentMenuId = null; emit('open-comment-fullscreen', cm.id)"
                  >
                    Expand full-screen chat
                  </button>
                  <button
                    type="button"
                    class="sf-cm-menu-item"
                    @click="openCommentMenuId = null; emit('close-comment-manual', cm.id)"
                  >
                    Close card manually
                  </button>
                </div>
              </div>
            </div>
          </div>

          <div class="sf-cm-anchor">
            <span v-if="!isCommentAttachedToDoc(cm, modelValue)" class="sf-detached-tag mono">Detached</span>
            <span>{{ cm.anchor.quote_exact ? `"${cm.anchor_label}"` : 'General note' }}</span>
          </div>

          <div class="sf-cm-thread">
            <div
              v-for="(msg, mi) in cm.messages"
              :key="mi"
              class="sf-cm-msg"
              :class="{ 'sf-cm-msg--user': msg.role === 'user' }"
            >
              {{ msg.text }}
            </div>
          </div>

          <div class="sf-cm-reply-row" @click.stop>
            <input
              v-model="commentReplyDrafts[cm.id]"
              class="sf-cm-reply-input"
              :placeholder="`Reply to ${cm.agent_name}…`"
              @keydown.enter.prevent="submitReply(cm.id)"
            />
            <button type="button" class="sf-mini-btn" @click="submitReply(cm.id)">Reply</button>
          </div>
        </div>
      </aside>
    </div>
  </section>
</template>

<style scoped>
.sf-editor-pane {
  flex: 1;
  min-width: 0;
  overflow-y: auto;
  padding: 28px 36px 72px;
  background: var(--ae-bg-canvas);
}
.sf-notepad-grid {
  width: 100%;
  max-width: 1060px;
  margin: 0 auto;
  display: flex;
  align-items: flex-start;
  gap: 36px;
}
.sf-notepad-grid--centered {
  max-width: 720px;
}
.sf-notepad-col {
  flex: 1;
  min-width: 0;
  max-width: 720px;
  display: flex;
  flex-direction: column;
  gap: 16px;
}
.sf-doc-title {
  font-size: 26px;
  font-weight: 700;
  letter-spacing: -0.025em;
  color: var(--ae-text-primary);
  line-height: 1.25;
}
.sf-doc-subtitle {
  margin-top: -10px;
  font-size: 12px;
  font-family: var(--ae-font-mono);
  color: var(--ae-text-muted);
  line-height: 1.45;
}

:deep(.sf-live-block--has-cm) {
  background: rgba(245, 191, 66, 0.09);
  border-radius: 5px;
  padding: 1px 6px;
  margin: 0 -6px;
}
:deep(.sf-live-block--active-cm) {
  background: rgba(245, 191, 66, 0.17);
  box-shadow: inset 2.5px 0 0 var(--ae-amber-fg, #f5bf42);
}

.sf-cm-trigger {
  position: absolute;
  right: -26px;
  top: 3px;
  width: 22px;
  height: 22px;
  border-radius: 6px;
  border: 1px solid transparent;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  opacity: 0;
  transition: opacity 110ms ease, background 110ms ease;
}
:deep(.sf-live-block:hover) .sf-cm-trigger,
:deep(.sf-live-block--has-cm) .sf-cm-trigger {
  opacity: 0.72;
}
.sf-cm-trigger:hover {
  opacity: 1 !important;
  background: var(--ae-bg-elevated);
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}
:deep(.sf-live-block--has-cm) .sf-cm-trigger {
  color: var(--ae-amber-fg, #f5bf42);
}

.sf-bottom-bar {
  position: sticky;
  bottom: 0;
  margin-top: auto;
  padding-top: 14px;
}
.sf-prompt-pill {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 7px 10px;
  border-radius: 10px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-surface);
}
.sf-prompt-pill:focus-within {
  border-color: var(--ae-accent-primary);
}
.sf-prompt-pill input {
  flex: 1;
  border: none;
  background: transparent;
  outline: none;
  font-size: 13px;
  color: var(--ae-text-primary);
}
.sf-canvas-insert-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  padding: 5px 9px;
  border-radius: 7px;
  border: 1px solid var(--ae-border-subtle);
  background: var(--ae-bg-elevated);
  color: var(--ae-text-secondary);
  font-size: 11.5px;
  font-weight: 550;
  white-space: nowrap;
  cursor: pointer;
  transition: background-color 110ms ease, color 110ms ease, border-color 110ms ease;
}
.sf-canvas-insert-btn:hover {
  background: var(--ae-bg-hover);
  border-color: var(--ae-border-default);
  color: var(--ae-text-primary);
}
.sf-send-btn {
  padding: 5px 12px;
  border-radius: 7px;
  border: none;
  background: var(--ae-accent-primary);
  color: #fff;
  font-size: 12px;
  font-weight: 600;
  cursor: pointer;
}
.sf-send-btn:hover {
  filter: brightness(1.08);
}

.sf-cm-rail {
  width: 288px;
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  gap: 10px;
  position: sticky;
  top: 0;
}
.sf-cm-rail-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  font-size: 11px;
  text-transform: uppercase;
  letter-spacing: 0.06em;
  color: var(--ae-text-muted);
  padding: 0 2px;
}
.sf-text-link {
  border: none;
  background: transparent;
  color: var(--ae-accent-primary);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
  padding: 2px 4px;
}
.sf-cm-card {
  border: 1px solid var(--ae-border-subtle);
  border-radius: 10px;
  background: var(--ae-bg-surface);
  padding: 10px 12px;
  display: flex;
  flex-direction: column;
  gap: 8px;
  cursor: pointer;
  transition: border-color 120ms ease, background 120ms ease;
}
.sf-cm-card--needs {
  border-color: rgba(245, 191, 66, 0.45);
}
.sf-cm-card--active {
  border-color: var(--ae-accent-primary);
  background: var(--ae-bg-elevated);
}
.sf-cm-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 6px;
}
.sf-cm-head-l {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.sf-cm-author {
  font-size: 12.5px;
  color: var(--ae-text-primary);
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}
.sf-cm-chip {
  font-size: 10px;
  padding: 1px 5px;
  border-radius: 4px;
  background: var(--ae-bg-canvas);
  color: var(--ae-text-muted);
  border: 1px solid var(--ae-border-subtle);
}
.sf-cm-head-r {
  display: flex;
  align-items: center;
  gap: 2px;
}
.sf-icon-btn {
  width: 22px;
  height: 22px;
  border-radius: 5px;
  border: none;
  background: transparent;
  color: var(--ae-text-muted);
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  font-size: 13px;
}
.sf-icon-btn:hover {
  background: var(--ae-bg-canvas);
  color: var(--ae-text-primary);
}
.sf-cm-more-wrap {
  position: relative;
}
.sf-cm-menu {
  position: absolute;
  right: 0;
  top: 24px;
  z-index: 20;
  min-width: 170px;
  background: var(--ae-bg-elevated);
  border: 1px solid var(--ae-border-default);
  border-radius: 8px;
  padding: 4px;
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.35);
  display: flex;
  flex-direction: column;
}
.sf-cm-menu-item {
  border: none;
  background: transparent;
  color: var(--ae-text-primary);
  text-align: left;
  font-size: 12px;
  padding: 6px 8px;
  border-radius: 5px;
  cursor: pointer;
}
.sf-cm-menu-item:hover {
  background: var(--ae-bg-surface);
}
.sf-cm-anchor {
  font-size: 11.5px;
  color: var(--ae-text-muted);
  border-left: 2px solid var(--ae-border-default);
  padding-left: 7px;
  display: flex;
  align-items: center;
  gap: 5px;
  flex-wrap: wrap;
}
.sf-detached-tag {
  font-size: 9.5px;
  padding: 0 4px;
  border-radius: 3px;
  background: rgba(245, 191, 66, 0.18);
  color: var(--ae-amber-fg, #f5bf42);
}
.sf-cm-thread {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.sf-cm-msg {
  font-size: 12.5px;
  line-height: 1.48;
  color: var(--ae-text-primary);
  white-space: pre-wrap;
}
.sf-cm-msg--user {
  background: var(--ae-bg-canvas);
  padding: 6px 8px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-subtle);
}
.sf-cm-reply-row {
  display: flex;
  gap: 6px;
}
.sf-cm-reply-input,
.sf-cm-new-input {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--ae-border-subtle);
  border-radius: 6px;
  background: var(--ae-bg-canvas);
  color: var(--ae-text-primary);
  font-size: 12px;
  padding: 5px 8px;
  outline: none;
  font-family: inherit;
}
.sf-cm-reply-input:focus,
.sf-cm-new-input:focus {
  border-color: var(--ae-accent-primary);
}
.sf-cm-draft-actions {
  display: flex;
  justify-content: flex-end;
  gap: 6px;
}
.sf-mini-btn {
  padding: 4px 9px;
  border-radius: 6px;
  border: 1px solid var(--ae-border-default);
  background: var(--ae-bg-canvas);
  color: var(--ae-text-primary);
  font-size: 11.5px;
  font-weight: 600;
  cursor: pointer;
}
.sf-mini-btn--primary {
  background: var(--ae-accent-primary);
  border-color: var(--ae-accent-primary);
  color: #fff;
}

@media (max-width: 960px) {
  .sf-editor-pane {
    padding: 20px 18px 64px;
  }
  .sf-notepad-grid {
    flex-direction: column;
    gap: 20px;
  }
  .sf-cm-rail {
    width: 100%;
    position: static;
  }
}

@media (max-width: 760px) {
  .sf-cm-reply-input,
  .sf-cm-new-input {
    font-size: 16px;
  }
}
</style>

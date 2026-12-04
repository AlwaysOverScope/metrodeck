<script setup lang="ts">
import { onMounted, onUnmounted } from 'vue';

const props = withDefaults(
  defineProps<{
    open: boolean;
    title: string;
    subtitle?: string;
    width?: string;
  }>(),
  {
    width: '460px',
  }
);

const emit = defineEmits<{
  (e: 'close'): void;
}>();

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape' && props.open) {
    emit('close');
  }
}

onMounted(() => window.addEventListener('keydown', onKeydown));
onUnmounted(() => window.removeEventListener('keydown', onKeydown));
</script>

<template>
  <Teleport to="body">
    <Transition name="ae-drawer">
      <div v-if="open" class="ae-drawer-scrim" @click.self="emit('close')">
        <aside
          class="ae-drawer-panel"
          :style="{ width: `min(${width}, 100vw)` }"
          role="dialog"
          :aria-label="title"
        >
          <header class="ae-drawer-head">
            <div class="ae-drawer-head__text">
              <slot name="eyebrow" />
              <h2 class="ae-drawer-title">{{ title }}</h2>
              <p v-if="subtitle" class="ae-drawer-sub">{{ subtitle }}</p>
            </div>
            <button
              type="button"
              class="ae-icon-btn"
              aria-label="Close panel"
              title="Close (Esc)"
              @click="emit('close')"
            >
              <svg viewBox="0 0 16 16" width="15" height="15" fill="none">
                <path
                  d="M4 4l8 8M12 4l-8 8"
                  stroke="currentColor"
                  stroke-width="1.5"
                  stroke-linecap="round"
                />
              </svg>
            </button>
          </header>

          <div v-if="$slots.subheader" class="ae-drawer-subheader">
            <slot name="subheader" />
          </div>

          <div class="ae-drawer-body">
            <slot />
          </div>

          <footer v-if="$slots.footer" class="ae-drawer-footer">
            <slot name="footer" />
          </footer>
        </aside>
      </div>
    </Transition>
  </Teleport>
</template>

<style scoped>
.ae-drawer-scrim {
  position: fixed;
  top: var(--ae-titlebar-height, 0px);
  right: 0;
  bottom: 0;
  left: 0;
  background: var(--ae-bg-overlay);
  backdrop-filter: blur(6px);
  -webkit-backdrop-filter: blur(6px);
  z-index: 65;
  display: flex;
  justify-content: flex-end;
}

@media (max-width: 768px) {
  .ae-drawer-scrim {
    top: 0;
  }
}

.ae-drawer-panel {
  height: 100%;
  max-height: 100dvh;
  background: var(--ae-bg-glass);
  backdrop-filter: blur(28px) saturate(160%);
  -webkit-backdrop-filter: blur(28px) saturate(160%);
  border-left: 1px solid var(--ae-border-default);
  box-shadow: var(--ae-shadow-popover);
  display: flex;
  flex-direction: column;
  will-change: transform;
  padding-top: var(--ae-safe-top, env(safe-area-inset-top, 0px));
}

.ae-drawer-head {
  padding: 18px 20px;
  border-bottom: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
  flex-shrink: 0;
}

.ae-drawer-head__text {
  min-width: 0;
}

.ae-drawer-title {
  margin: 0;
  font-size: 16px;
  font-weight: 650;
  letter-spacing: -0.02em;
  line-height: 1.25;
}

.ae-drawer-sub {
  margin: 3px 0 0;
  font-size: 12px;
  color: var(--ae-text-secondary);
}

.ae-drawer-subheader {
  border-bottom: 1px solid var(--ae-border-subtle);
  flex-shrink: 0;
}

.ae-drawer-body {
  flex: 1;
  overflow-y: auto;
  -webkit-overflow-scrolling: touch;
  padding: 18px 20px calc(20px + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)));
  display: flex;
  flex-direction: column;
  gap: 16px;
}

.ae-drawer-footer {
  padding: 14px 20px calc(14px + var(--ae-safe-bottom, env(safe-area-inset-bottom, 0px)));
  border-top: 1px solid var(--ae-border-subtle);
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 8px;
  flex-shrink: 0;
}
</style>

<script setup lang="ts">
import { useMediaQuery } from '@vueuse/core'
import BrandLogo from '~/components/Brand/BrandLogo.vue'

const props = defineProps<{ workspace?: boolean }>()
const { width, maximum, collapsed, toggle, resize, commit, rail, minimum } = useSidebarSize()
const desktop = useMediaQuery(props.workspace ? '(min-width: 768px)' : '(min-width: 1024px)')
const compact = computed(() => desktop.value && collapsed.value)
const toggleLabel = computed(() => compact.value ? 'Развернуть боковую панель' : 'Свернуть боковую панель')
const dragging = ref(false)

function startResize(event: PointerEvent) {
  if (!event.isPrimary || event.button !== 0) return
  const handle = event.currentTarget as HTMLElement
  handle.setPointerCapture(event.pointerId)
  dragging.value = true
}

function endResize() {
  dragging.value = false
  commit()
}

function resizeByKey(event: KeyboardEvent) {
  const values: Record<string, number> = {
    ArrowLeft: width.value <= minimum ? rail : width.value - 16,
    ArrowRight: compact.value ? minimum : width.value + 16,
    Home: rail,
    End: maximum.value
  }
  const value = values[event.key]
  if (value === undefined) return
  event.preventDefault()
  resize(value)
  commit()
}

onBeforeUnmount(endResize)
</script>

<template>
  <aside class="sidebar-panel" :class="{ 'is-compact': compact, 'is-resizing': dragging }">
    <div class="sidebar-scroll">
      <div class="sidebar-heading">
        <BrandLogo :compact="compact" />
        <button v-if="desktop" type="button" class="sidebar-toggle" :title="toggleLabel"
          :aria-label="toggleLabel" :aria-expanded="!compact" @click="toggle">
          <UIcon :name="compact ? 'i-lucide-panel-left-open' : 'i-lucide-panel-left-close'" />
        </button>
      </div>
      <slot :compact="compact" :expand="toggle" />
    </div>
    <div v-if="desktop" class="sidebar-handle" role="separator" aria-orientation="vertical"
      tabindex="0" aria-label="Ширина боковой панели" :aria-valuemin="rail" :aria-valuemax="maximum"
      :aria-valuenow="width" :aria-valuetext="compact ? 'Только значки' : width + ' пикселей'"
      @pointerdown="startResize" @pointermove="dragging && resize($event.clientX)"
      @pointerup="endResize" @pointercancel="endResize" @lostpointercapture="endResize" @keydown="resizeByKey" />
  </aside>
</template>

<style scoped>
.sidebar-panel {
  overflow: visible;
  padding: 0;
  container-type: inline-size;
}
.sidebar-scroll {
  display: flex;
  flex-direction: column;
  height: 100%;
  overflow: auto;
  overscroll-behavior: contain;
  scrollbar-width: thin;
}
.vault-sidebar .sidebar-scroll { padding: 0 16px; }
.vault-sidebar .sidebar-heading { padding-inline: 0; }
.vault-sidebar.is-compact .sidebar-scroll { padding-inline: 10px; }
.vault-sidebar.is-compact .sidebar-scroll :deep(.workspace-switch) {
  margin: 0 0 20px;
  padding: 6px;
  justify-content: center;
}
.vault-sidebar.is-compact .sidebar-scroll :deep(.workspace-switch > :not(.workspace-avatar)) { display: none; }
.vault-sidebar.is-compact .sidebar-scroll :deep(.sidebar-user) { flex-direction: column; }
.vault-sidebar.is-compact .sidebar-scroll :deep(.sidebar-profile) { flex: none; }
.vault-sidebar.is-compact .sidebar-scroll :deep(.sidebar-bottom) { padding: 16px 0 0; }
.sidebar-heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 24px 16px 0;
}
.sidebar-heading :deep(.brand) { min-width: 0; overflow: hidden; }
@container (max-width: 236px) {
  .sidebar-heading :deep(.light-wordmark img) { width: 100px; }
  .sidebar-heading :deep(.brand-light) { display: none; }
}
.sidebar-toggle {
  display: grid;
  place-items: center;
  flex: none;
  width: 34px;
  height: 34px;
  border-radius: 8px;
  color: #64748b;
  cursor: pointer;
}
.sidebar-toggle:hover, .sidebar-toggle:focus-visible { background: #f1f5f9; color: var(--ui-primary); }
.sidebar-toggle .iconify { width: 19px; height: 19px; }
.sidebar-handle {
  position: absolute;
  inset: 0 -5px 0 auto;
  width: 10px;
  touch-action: none;
  cursor: col-resize;
  user-select: none;
}
.sidebar-handle::after {
  content: '';
  position: absolute;
  inset: 0 4px;
  background: transparent;
  transition: background .15s;
}
.sidebar-handle:hover::after, .sidebar-handle:focus-visible::after, .is-resizing .sidebar-handle::after {
  background: var(--ui-primary);
}
.sidebar-panel.is-compact .sidebar-heading { flex-direction: column; padding: 20px 0 14px; }
.is-compact .sidebar-scroll { overflow-x: hidden; scrollbar-width: none; }
.projects-sidebar.is-compact .sidebar-scroll :deep(> div:not(.sidebar-heading)) { padding-inline: 10px; }
.is-compact .sidebar-scroll :deep(nav :is(a, button, summary)),
.is-compact .sidebar-scroll :deep(.add-category) {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 0;
  padding: 0;
  width: 100%;
  min-height: 44px;
  margin-inline: 0;
  font-size: 0;
}
.is-compact .sidebar-scroll :deep(nav :is(a, button, summary) > .iconify:first-child),
.is-compact .sidebar-scroll :deep(.add-category > .iconify) {
  width: 20px;
  height: 20px;
  font-size: 20px;
  flex: none;
}
.is-compact .sidebar-scroll :deep(nav :is(a, button, summary) > :is(span:not(.iconify, .category-dot, .kaban-stage-dot), small, .iconify:last-child:not(:first-child))),
.is-compact .sidebar-scroll :deep(nav > :is(h2, p)),
.is-compact .sidebar-scroll :deep(.navigation-label > span),
.is-compact .sidebar-scroll :deep(.sidebar-label:not(.category-label)) { display: none; }

.is-compact .sidebar-scroll :deep(:is(.project-task-links, .folder-projects, .category-folder-children)) {
  margin: 0;
  padding: 0;
  border: 0;
}
.is-compact .sidebar-scroll :deep(:is(.navigation-label, .category-label, .board-categories-heading)) {
  justify-content: center;
  padding: 0;
}

.is-compact .sidebar-scroll :deep(.category-label),
.is-compact .sidebar-scroll :deep(.board-categories-heading) {
  flex-direction: column;
  gap: 6px;
  margin-block: 12px;
}
.is-compact .sidebar-scroll :deep(:is(.category-page-link, .kaban-sidebar-heading, .board-categories-heading > button:first-child)) {
  font-size: 0;
  padding: 0;
  display: grid;
  place-items: center;
  width: 40px;
  min-height: 36px;
}
.is-compact .sidebar-scroll :deep(.kaban-category-branch) { flex-direction: column; }
.is-compact .sidebar-scroll :deep(.kaban-sidebar-actions) { padding: 0; }
.sidebar-scroll :deep(.compact-category-icon) { display: none; }
.is-compact .sidebar-scroll :deep(.compact-category-icon) { display: block; width: 18px; height: 18px; }
.is-compact .sidebar-scroll :deep(.board-categories-heading > button:last-child:not(:first-child)) {
  display: grid;
  place-items: center;
  font-size: 15px;
}
.is-compact .sidebar-scroll :deep(.kaban-category-toggle) { min-height: 28px; }
</style>

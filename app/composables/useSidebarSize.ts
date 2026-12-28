import { createSharedComposable, useLocalStorage, useWindowSize } from '@vueuse/core'

const rail = 68
const minimum = 212

export const useSidebarSize = createSharedComposable(() => {
  const { width: viewport } = useWindowSize()
  const saved = useLocalStorage('workspace-sidebar', { width: 256, collapsed: false }, { initOnMounted: true })
  const maximum = computed(() => Math.min(440, Math.floor(viewport.value * 0.4)))
  const draft = ref<number>()
  const width = computed(() => draft.value ?? (saved.value.collapsed ? rail : Math.min(saved.value.width, maximum.value)))
  const style = computed(() => ({ '--navigation-width': width.value + 'px' }))

  function resize(value: number) {
    draft.value = value < (minimum + rail) / 2 ? rail : Math.max(minimum, Math.min(value, maximum.value))
  }

  function commit() {
    if (draft.value === undefined) return
    saved.value = draft.value === rail
      ? { ...saved.value, collapsed: true }
      : { width: draft.value, collapsed: false }
    draft.value = undefined
  }

  function toggle() {
    saved.value = { ...saved.value, collapsed: !saved.value.collapsed }
  }

  return { style, width, maximum, collapsed: computed(() => width.value === rail), resize, commit, toggle, rail, minimum }
})

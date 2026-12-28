<script setup lang="ts">
const router = useRouter()
const route = useRoute()

// Vue Router tracks same-app entries, including the query that selects a section.
const previous = computed(() => {
  const current = route.fullPath
  const back = router.options.history.state.back
  return typeof back === 'string' && back.startsWith('/') && !back.startsWith('//')
    && !back.startsWith('/auth/') && back !== current ? back : null
})

function goBack() {
  if (previous.value) router.back()
  else if (route.path !== '/') void router.push('/')
}
</script>

<template>
  <nav class="workspace-navigation" aria-label="Навигация по страницам">
    <button type="button" aria-label="Назад" title="Назад" :disabled="!previous && route.path === '/'" @click="goBack">
      <UIcon name="i-lucide-arrow-left" />
    </button>
    <NuxtLink to="/" aria-label="Главная" title="Главная">
      <UIcon name="i-lucide-house" />
    </NuxtLink>
  </nav>
</template>

<style scoped>
.workspace-navigation { display: flex; align-items: center; gap: 3px; flex: none; }
.workspace-navigation :is(a, button) {
  display: grid;
  place-items: center;
  width: 36px;
  height: 36px;
  border-radius: 10px;
  color: #64748b;
  cursor: pointer;
}
.workspace-navigation :is(a, button:enabled):hover { background: #e8edf5; color: var(--ui-primary); }
.workspace-navigation :focus-visible { outline: 2px solid var(--ui-primary); outline-offset: 1px; }
.workspace-navigation button:disabled { opacity: .4; cursor: default; }
.workspace-navigation .iconify { width: 21px; height: 21px; }
@media (max-width: 480px) {
  .workspace-navigation { gap: 0; }
  .workspace-navigation :is(a, button) { width: 32px; }
}
</style>

<script setup lang="ts">
defineProps<{ back?: boolean }>()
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
  else void router.push('/')
}
</script>

<template>
  <button v-if="back" class="workspace-back" type="button" aria-label="Назад" title="Назад" @click="goBack">
    <UIcon name="i-lucide-arrow-left" />
  </button>
  <NuxtLink v-else to="/" class="workspace-home" exact-active-class="is-home" aria-label="Главная" title="Главная">
    <UIcon name="i-lucide-house" />
  </NuxtLink>
</template>

<style scoped>
.workspace-home, .workspace-back {
  display: grid;
  place-items: center;
  flex: none;
  width: 36px;
  height: 36px;
  border-radius: 10px;
  color: #64748b;
  cursor: pointer;
}
:is(.workspace-home, .workspace-back):hover { background: #e8edf5; color: var(--ui-primary); }
:is(.workspace-home, .workspace-back):focus-visible { outline: 2px solid var(--ui-primary); outline-offset: 1px; }
.workspace-home.is-home {
  border-radius: 50%;
  color: var(--color-magnat-700);
  background: var(--color-magnat-100);
  box-shadow: inset 0 0 0 1px var(--color-magnat-200);
}
:is(.workspace-home, .workspace-back) .iconify { width: 21px; height: 21px; }
@media (max-width: 480px) {
  .workspace-home, .workspace-back { width: 32px; height: 32px; }
}
</style>

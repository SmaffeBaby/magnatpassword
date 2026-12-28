<script setup lang="ts">
import { useLocalAssistant } from '~/composables/assistant/useLocalAssistant'

const c = reactive(useLocalAssistant())
const AssistantPanel = defineAsyncComponent(() => import('./AssistantPanel.vue'))
// Keep the conversation mounted after the first open, including while a reply streams.
const started = ref(false)
watch(() => c.open, open => { if (open) started.value = true })
</script>

<template>
  <template v-if="c.visible">
    <UButton class="local-assistant-trigger" icon="i-lucide-sparkles" label="Помощник" size="lg" aria-label="Открыть локального помощника" @click="c.open = true" />
    <AssistantPanel v-if="started" :c="c" />
  </template>
</template>

<style scoped>
.local-assistant-trigger{position:fixed;right:24px;bottom:max(24px,env(safe-area-inset-bottom));z-index:40;box-shadow:0 8px 30px #17233222;border-radius:24px}
</style>

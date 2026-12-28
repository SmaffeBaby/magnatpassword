<script setup lang="ts">
import { useObjectUrl } from '@vueuse/core'

const props = defineProps<{ image: Blob; blur?: number }>()
const src = useObjectUrl(() => props.image)
</script>

<template>
  <img :src="src" alt="" class="background-image" :style="{ '--blur': (blur ?? 0) + 'px' }" />
</template>

<style scoped>
.background-image {
  position: absolute;
  inset: calc(-2 * var(--blur));
  width: calc(100% + 4 * var(--blur));
  height: calc(100% + 4 * var(--blur));
  max-width: none;
  object-fit: cover;
  filter: blur(var(--blur));
}
</style>

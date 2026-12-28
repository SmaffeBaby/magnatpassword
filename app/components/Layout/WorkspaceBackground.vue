<script setup lang="ts">
import BackgroundImage from './BackgroundImage.vue'

const wallpaper = useWorkspaceBackgroundStore()
const route = useRoute()
const visible = computed(() => !wallpaper.draft.homeOnly || route.path === '/')
</script>

<template>
  <div v-if="visible && wallpaper.current" class="workspace-background" aria-hidden="true">
    <BackgroundImage :image="wallpaper.current.image" :blur="wallpaper.current.blur" />
  </div>
</template>

<style>
.workspace-background {
  position: fixed;
  inset: 0;
  pointer-events: none;
  overflow: hidden;
  z-index: -1;
}
:is(.home-shell, .vault-shell):has(> .workspace-background) {
  isolation: isolate;
  background: #f8fafc;
}
.home-shell:has(> .workspace-background) > .home-topbar {
  background: #ffffffdc;
  backdrop-filter: blur(16px);
}
.workspace-background::after {
  content: '';
  position: absolute;
  inset: 0;
  background: #f8fafc80;
}
.home-shell:has(> .workspace-background) > .home-center .password-launch-card {
  background-color: #fffffff0;
}
</style>

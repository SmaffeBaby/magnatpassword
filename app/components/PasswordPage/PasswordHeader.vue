<script setup lang="ts">
import WorkspaceNavigation from '~/components/Layout/WorkspaceNavigation.vue'
import ApplicationSwitcher from '~/components/Layout/ApplicationSwitcher.vue'
import AccountControls from '~/components/AccountPage/AccountControls.vue'
import type { AppNotification } from '~~/shared/types/subscriptions'

const emit = defineEmits<{ toggleMenu: []; openEntry: [notification: AppNotification] }>()
</script>

<template>
  <div class="password-header-context">
    <button class="mobile-menu" aria-label="Открыть меню" @click="emit('toggleMenu')"><UIcon name="i-lucide-menu" /></button>
    <WorkspaceNavigation back />
  </div>
  <ApplicationSwitcher />
  <AccountControls @open-entry="emit('openEntry', $event)" />
</template>

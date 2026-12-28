<script setup lang="ts">
import { useAppSession } from '~/composables/auth/useAppSession'

useAppSession()
const hub = useChatHubStore()
const serviceTabs = useServiceTabsStore()
</script>
<template><UApp><NuxtLayout><NuxtPage :page-key="route => `${serviceTabs.activeId}:${route.path}`" /></NuxtLayout><ReleasesNativeAppUpdates/><ClientOnly><EditorsOfficeHost/><LazyChatsChatDrawer v-if="hub.opened"/><AssistantLocalAssistant/></ClientOnly></UApp></template>

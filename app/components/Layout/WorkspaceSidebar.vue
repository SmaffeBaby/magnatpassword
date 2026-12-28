<script setup lang="ts">
import SidebarPanel from './SidebarPanel.vue'
import CurrentAccountAvatar from '~/components/AccountPage/CurrentAccountAvatar.vue'
import VaultSwitcher from '~/components/PasswordPage/VaultSwitcher.vue'
defineProps<{ open?: boolean; section: string }>()
const vaultId = defineModel<string>('vaultId', { default: 'all' })
const auth = useAuthStore(), team = useTeamStore()
onMounted(() => team.refreshMe())
</script>
<template>
 <SidebarPanel v-slot="{ compact }" workspace class="vault-sidebar" :aria-label="section" :class="{'is-open':open}">
  <VaultSwitcher v-model="vaultId" />
  <p class="sidebar-label">{{ section }}</p>
  <slot/>
  <div class="sidebar-bottom"><div class="sidebar-user"><NuxtLink to="/profile" class="sidebar-profile" aria-label="Мой профиль" title="Мой профиль"><CurrentAccountAvatar/><span v-if="!compact"><strong>{{ team.me?.person.fullName||'Мой профиль' }}</strong><small>{{ auth.user?.email }}</small></span></NuxtLink><button title="Выйти" aria-label="Выйти" @click="auth.logout()"><UIcon name="i-lucide-log-out"/></button></div></div>
 </SidebarPanel>
</template>

<script setup lang="ts">
import ProjectSpaces from './ProjectSpaces.vue'
import ProjectChats from './ProjectChats.vue'
import ProjectPasswords from './ProjectPasswords.vue'
import ProjectDocuments from './ProjectDocuments.vue'
import ProjectMemberSections from './ProjectMemberSections.vue'
import ProjectRoles from './ProjectRoles.vue'
import { canViewProjectSection, projectMemberRoleName, projectPermissionOptions, type ProjectSectionPermissions } from '~~/shared/utils/project-permissions'
import { useQueryClient } from '@tanstack/vue-query'
import UserPicker from '~/components/Shared/UserPicker.vue'
import PersonAvatar from '~/components/Shared/PersonAvatar.vue'
import ProjectEstimate from './ProjectEstimate.vue'
import ProjectInputData from './ProjectInputData.vue'
import ProjectContracts from './ProjectContracts.vue'
import ProjectExecution from './ProjectExecution.vue'
import ProjectClosing from './ProjectClosing.vue'
import ProjectProcessMap from './ProjectProcessMap.vue'
import ProjectCompanyDirectory from './ProjectCompanyDirectory.vue'
import ProjectTemplateDirectory from './ProjectTemplateDirectory.vue'
import ProjectOverview from './ProjectOverview.vue'
import ProjectSummary from './ProjectSummary.vue'
import ProjectDirectory from './ProjectDirectory.vue'
import ProjectDashboardSettings from './ProjectDashboardSettings.vue'
import { projectStages } from '~~/shared/utils/project-dashboard'
import type { Project, ProjectMember, ProjectPermission, ProjectRole } from '~~/shared/types/projects'
import type { TeamPerson } from '~~/shared/types/team'

const props = defineProps<{ projectId?: string; section?: 'spaces' | 'chats' | 'passwords' | 'documents' | 'economy' | 'counterparties' | 'legal-entities' | 'document-templates' | 'input-documents' | 'estimate' | 'contracts' | 'execution' | 'closing' | 'relationships' }>()
const route = useRoute()
const directoryTab = computed(() => ['counterparties','legal-entities','document-templates'].includes(String(route.query.tab)) ? String(route.query.tab) : 'projects')
const directoryTitle = computed(() => directoryTab.value === 'document-templates' ? 'Шаблоны документов' : directoryTab.value === 'counterparties' ? 'Контрагенты' : directoryTab.value === 'legal-entities' ? 'Наши Юр. лица' : 'Проекты')
const activeStage = computed(() => projectStages.find(stage => stage.key === props.section))
const isSpacesPage = computed(() => props.section === 'spaces')
const isProcessPage = computed(() => props.section === 'relationships')
const auth = useAuthStore(), access = useProjectAccess(), client = useQueryClient()
const projects = useProjectsData()
const createOpen = ref(false), name = ref(''), busy = ref(false), error = ref('')
const currentProject = computed(() => projects.data.value?.find(project => project.id === props.projectId))
const selectedId = ref(''), selected = computed(() => projects.data.value?.find(project => project.id === selectedId.value))
const detailsOpen = computed({ get: () => !!selectedId.value, set: (open: boolean) => { if (!open) selectedId.value = '' } })
const ownershipTransfer = ref<{ projectId: string; revision: number; userId: string; name: string } | null>(null)
const transferOpen = computed({
  get: () => !!ownershipTransfer.value,
  set: (open: boolean) => { if (!open) ownershipTransfer.value = null }
})
const person = ref<TeamPerson | null>(null), inviteRole = ref('observer'), editName = ref('')
const roleOptions = computed(() => (selected.value?.roles ?? [])
  .filter(role => role.id !== 'administrator' || selected.value?.permission === 'owner')
  .map(role => ({ label: role.name, value: role.id })))
function canManageMember(member: ProjectMember) {
  return selected.value?.canManageMembers && member.permission !== 'owner'
    && (selected.value.permission === 'owner' || (member.projectRoleId !== 'administrator' && member.userId !== auth.user?.id))
}
function memberRoleOptions(project: Project, member: ProjectMember) {
  const options = member.projectRoleId ? [...roleOptions.value] : [
    { label: `${projectMemberRoleName(project, member)} · индивидуально`, value: 'individual', disabled: true },
    ...roleOptions.value
  ]
  if (canTransferOwnership(project, member)) options.push({ label: 'Владелец…', value: 'transfer-ownership' })
  return options
}
function canTransferOwnership(project: Project, member: ProjectMember) {
  return project.permission === 'owner' && member.permission !== 'owner' && member.permission !== 'hidden' && member.hasAccess
}
watch(selected, project => { editName.value = project?.name ?? '' })
watch(() => props.projectId, () => { selectedId.value = ''; createOpen.value = false; error.value = '' })
watch(selectedId, () => { person.value = null; inviteRole.value = 'observer'; error.value = ''; ownershipTransfer.value = null })
watch(() => access.data.value?.allowed, allowed => { if (!allowed) { selectedId.value = ''; createOpen.value = false } })
watch(() => projects.error.value, failure => { if ((failure as any)?.statusCode === 403) access.refetch() })
async function refresh() { await Promise.all([access.refetch(), projects.refetch()]) }
async function mutate(action: () => Promise<unknown>, success?: () => void) {
  if (busy.value) return
  const userId = auth.user?.id
  busy.value = true; error.value = ''
  try {
    await action()
    if (auth.user?.id !== userId) return
    await client.invalidateQueries({ queryKey: ['account', userId, 'projects'] })
    success?.()
  } catch (failure: any) {
    if (auth.user?.id !== userId) return
    error.value = failure?.data?.message || 'Не удалось сохранить проект'
    if (failure?.statusCode === 403) await access.refetch()
    if ([404, 409].includes(failure?.statusCode)) await projects.refetch()
  } finally { busy.value = false }
}
function create() {
  if (!name.value.trim()) return
  let id = ''
  mutate(async () => { const result = await sharedRequest<{ id: string }>('/api/projects', { method: 'POST', body: { name: name.value.trim() } }); id = result.id }, () => { createOpen.value = false; name.value = ''; navigateTo(`/projects/${id}`) })
}
function rename() {
  const project = selected.value
  if (!project || !editName.value.trim()) return
  mutate(() => sharedRequest(`/api/projects/${project.id}`, { method: 'PUT', body: { name: editName.value.trim(), revision: project.revision } }))
}
function setMember(userId: string, next: ProjectPermission, sections?: ProjectSectionPermissions) {
  const project = selected.value
  if (!project) return
  mutate(() => sharedRequest(`/api/projects/${project.id}/members`, { method: 'PUT', body: { userId, permission: next, sections, revision: project.revision } }))
}
function assignRole(userId: string, roleId: string) {
  const project = selected.value
  if (!project || !roleOptions.value.some(role => role.value === roleId)) return
  mutate(() => sharedRequest(`/api/projects/${project.id}/members`, { method: 'PUT', body: { userId, roleId, revision: project.revision } }), () => {
    if (person.value?.id === userId) person.value = null
  })
}
function changeMemberRole(member: ProjectMember, roleId: string) {
  if (roleId !== 'transfer-ownership') {
    assignRole(member.userId, roleId)
    return
  }
  const project = selected.value
  if (!project || !canTransferOwnership(project, member) || busy.value) return
  ownershipTransfer.value = {
    projectId: project.id,
    revision: project.revision,
    userId: member.userId,
    name: member.fullName || member.email
  }
}
function confirmOwnershipTransfer() {
  const transfer = ownershipTransfer.value
  if (!transfer || transfer.projectId !== selectedId.value || busy.value) return
  transferOpen.value = false
  mutate(() => sharedRequest(`/api/projects/${transfer.projectId}/ownership`, {
    method: 'POST',
    body: { userId: transfer.userId, revision: transfer.revision }
  }), () => { inviteRole.value = 'observer' })
}
function saveRole(role: Omit<ProjectRole, 'id'> & { id?: string }, done: () => void) {
  const project = selected.value
  if (!project) return
  mutate(() => sharedRequest(`/api/projects/${project.id}/roles`, { method: 'PUT', body: { ...role, revision: project.revision } }), done)
}
function removeMember(userId: string) {
  const project = selected.value
  if (project) mutate(() => sharedRequest(`/api/projects/${project.id}/members`, { method: 'DELETE', body: { userId, revision: project.revision } }))
}
function open(project: Project) { selectedId.value = project.id; editName.value = project.name }
function showCreate() { name.value = ''; error.value = ''; createOpen.value = true }
watch([()=>route.query.create,()=>access.data.value?.allowed],([create,allowed])=>{if(create==='1'&&allowed&&!props.projectId)showCreate()},{immediate:true})
</script>

<template>
  <section class="projects-workspace" :class="{ 'projects-workspace--spaces': isSpacesPage }">
    <NuxtLink v-if="projectId && !isSpacesPage" :to="section?`/projects/${projectId}`:'/projects'" class="project-list-back"><UIcon name="i-lucide-arrow-left"/>{{ section?'К проекту':'Все проекты' }}</NuxtLink>
    <div v-if="!projectId" class="projects-heading"><div><h1>{{ directoryTitle }}<span class="title-dot">.</span></h1><p>{{ directoryTab === 'projects' ? 'Ваши проекты и люди, с которыми вы работаете.' : directoryTab === 'document-templates' ? 'Общее хранилище шаблонов по этапам проектов.' : 'Общая база компаний для ваших проектов.' }}</p></div><UButton v-if="access.data.value?.allowed && directoryTab === 'projects'" label="Создать проект" icon="i-lucide-plus" size="lg" @click="showCreate" /></div>
    <p v-if="access.isPending.value" class="projects-state"><UIcon name="i-lucide-loader-circle" class="animate-spin" /> Проверяем доступ…</p>
    <UAlert v-else-if="access.error.value" color="error" title="Не удалось проверить доступ" :actions="[{ label: 'Повторить', onClick: () => access.refetch() }]" />
    <UAlert v-else-if="!access.data.value?.allowed" color="neutral" title="Доступ к проектам закрыт" description="Войдите в аккаунт, чтобы работать с проектами." />
    <template v-else>

      <ProjectTemplateDirectory v-if="!projectId && directoryTab === 'document-templates'"/>
      <ProjectCompanyDirectory v-else-if="!projectId && directoryTab !== 'projects'" :key="directoryTab" :own-only="directoryTab === 'legal-entities'"/>
      <template v-else><UAlert v-if="projects.error.value" color="error" title="Не удалось загрузить проекты" :actions="[{ label: 'Повторить', onClick: refresh }]" class="mb-5" />
      <p v-if="projects.isPending.value" class="projects-state">Загружаем проекты…</p>
      <template v-else-if="projectId">
        <template v-if="currentProject">
          <header v-if="!isSpacesPage" class="projects-heading project-page-heading"><div><span class="eyebrow">{{ activeStage?`ЭТАП ${activeStage.number}`:'ПРОЕКТ' }}</span><h1>{{ section==='chats'?'Чаты проекта':section==='passwords'?'Пароли проекта':section==='documents'?'Документы проекта':section==='economy'?'Экономика проекта':section==='counterparties'?'Контрагенты':section==='legal-entities'?'Наши юр. лица':section==='document-templates'?'Шаблоны документов':isProcessPage?'Взаимосвязь':activeStage?activeStage.label:currentProject.name }}<span class="title-dot">.</span></h1><p>{{ section?currentProject.name:'Обзор проекта и его участники.' }}</p></div><div class="project-heading-actions"><ProjectDashboardSettings v-if="section==='economy' && canViewProjectSection(currentProject, 'economy')" :key="currentProject.id" :project-id="currentProject.id"/><UButton color="neutral" variant="outline" icon="i-lucide-settings" label="Настройки проекта" @click="open(currentProject)"/></div></header>
          <UAlert v-if="section && section!=='spaces' && section!=='passwords' && section!=='chats' && !canViewProjectSection(currentProject, section==='documents'?'documents':'economy')" color="neutral" title="Нет доступа к разделу проекта" description="Владелец проекта может предоставить доступ в настройках участников." />
          <template v-else>
          <ProjectSpaces v-if="section==='spaces'" :key="currentProject.id" :project="currentProject"/>
          <ProjectChats v-else-if="section==='chats'" :key="currentProject.id" :project="currentProject"/>
          <ProjectPasswords v-else-if="section==='passwords'" :key="currentProject.id" :project="currentProject"/>
          <ProjectDocuments v-else-if="section==='documents'" :key="currentProject.id" :project="currentProject"/>
          <ProjectInputData v-else-if="section === 'input-documents'" :key="currentProject.id" :project="currentProject"/>
          <ProjectEstimate v-else-if="section === 'estimate'" :key="currentProject.id" :project="currentProject" />
          <ProjectContracts v-else-if="section === 'contracts'" :key="currentProject.id" :project="currentProject"/>
          <ProjectExecution v-else-if="section === 'execution'" :key="currentProject.id" :project="currentProject"/>
          <ProjectClosing v-else-if="section === 'closing'" :key="currentProject.id" :project="currentProject"/>
          <ProjectProcessMap v-else-if="isProcessPage" :key="currentProject.id+'-process'" :project="currentProject"/>
          <section v-else-if="activeStage" class="project-documents-empty" :aria-label="`${activeStage.label} проекта`"><span class="project-documents-icon"><UIcon :name="activeStage.icon"/></span><h2>{{ activeStage.label }} проекта</h2><NuxtLink :to="`/projects/${currentProject.id}`" class="subscription-card-link">Вернуться к проекту →</NuxtLink></section>
          <template v-else>
          <ProjectOverview v-if="section==='economy'" :key="currentProject.id" :project="currentProject"/>
          <ProjectTemplateDirectory v-else-if="section==='document-templates'"/>
          <ProjectCompanyDirectory v-else-if="section==='counterparties'||section==='legal-entities'" :own-only="section==='legal-entities'"/>
          <ProjectSummary v-else :key="currentProject.id" :project="currentProject" @settings="open(currentProject)"/>
          </template>
          </template>
        </template>
        <div v-else-if="!projects.error.value" class="projects-empty"><UIcon name="i-lucide-folder-lock"/><h1>Проект недоступен</h1><p>Проверьте ссылку или попросите владельца проекта предоставить доступ.</p><UButton to="/projects" label="Все проекты" color="neutral" variant="outline"/></div>
      </template>
      <ProjectDirectory v-else-if="!projects.error.value" :projects="projects.data.value||[]" @settings="open"/>
      <div v-else-if="!projects.error.value" class="projects-empty"><UIcon name="i-lucide-folder-plus" /><h2>Первый проект начинается здесь</h2><p>Создайте проект, добавьте участников и настройте их права.</p><UButton label="Создать проект" icon="i-lucide-plus" @click="showCreate" /></div>
      </template>
    </template>
    <UModal v-model:open="createOpen" title="Создать проект" description="Участников и их права можно добавить после создания." :dismissible="!busy">
      <template #body><form class="space-y-5" @submit.prevent="create"><UFormField label="Название проекта" required><UInput v-model="name" class="w-full" placeholder="Например, Обновление сайта" :maxlength="120" required :disabled="busy" /></UFormField><UAlert v-if="error" color="error" :description="error" /><UButton type="submit" label="Создать проект" :loading="busy" :disabled="!name.trim()" /></form></template>
    </UModal>
    <UModal v-model:open="detailsOpen" :title="selected ? 'Настройки проекта' : 'Проект недоступен'" :description="selected ? `${selected.name} · Участники и права доступа.` : 'Проект больше недоступен.'" :dismissible="!busy" :ui="{ content: 'sm:max-w-2xl' }">
      <template #body>
        <template v-if="selected">
          <form v-if="selected.permission !== 'viewer'" class="project-rename" @submit.prevent="rename"><UFormField label="Название проекта" class="min-w-0 flex-1"><UInput v-model="editName" class="w-full" required :maxlength="120" :disabled="busy" /></UFormField><UButton type="submit" label="Сохранить" color="neutral" variant="outline" :loading="busy" :disabled="!editName.trim() || editName.trim() === selected.name" /></form>
          <UAlert v-if="error" color="error" :description="error" class="mb-4" />
          <h2 class="font-semibold text-sm">Участники проекта</h2>
          <div class="project-members">
            <div v-for="member in selected.members" :key="member.userId" class="project-member">
              <PersonAvatar :name="member.fullName || member.email" />
              <div class="project-member-person"><NuxtLink :to="`/team/${member.userId}`" class="project-member-profile">{{ member.fullName || member.email }}</NuxtLink><small>{{ member.email }}<template v-if="member.permission === 'hidden'"> · Доступ закрыт</template></small></div>
              <template v-if="canManageMember(member)">
                <div class="flex flex-wrap gap-2">
                  <USelect :model-value="member.projectRoleId ?? 'individual'" :items="memberRoleOptions(selected, member)" :disabled="busy" :aria-label="`Роль ${member.fullName || member.email}`" @update:model-value="value => changeMemberRole(member, String(value))" />
                  <USelect v-if="!member.projectRoleId && selected.permission === 'owner' && member.permission !== 'owner'" :model-value="member.permission" :items="projectPermissionOptions" :disabled="busy" :aria-label="`Права ${member.fullName || member.email}`" @update:model-value="value => setMember(member.userId, value as ProjectPermission)" />
                </div>
                <UButton icon="i-lucide-x" color="neutral" variant="ghost" :aria-label="`Убрать участника ${member.fullName || member.email}`" :disabled="busy" @click="removeMember(member.userId)" />
              </template>
              <span v-else class="project-member-role">{{ projectMemberRoleName(selected, member) }}</span>
            </div>
          </div>
          <template v-if="selected.canManageMembers">
            <form :key="selected.id" class="project-invite" @submit.prevent="person && assignRole(person.id, inviteRole)">
              <h3>Добавить участника</h3>
              <UserPicker v-model="person" :project-id="selected.id" :disabled="busy" />
              <div class="project-invite-actions">
                <USelect v-model="inviteRole" :items="roleOptions" aria-label="Роль нового участника" :disabled="busy" />
                <UButton type="submit" label="Добавить" icon="i-lucide-user-plus" :loading="busy" :disabled="!person || selected.members.some(member => member.userId === person?.id)" />
              </div>
            </form>
            <ProjectRoles :key="selected.id" :roles="selected.roles ?? []" :busy="busy" @save="saveRole" />
          </template>
          <ProjectMemberSections :project="selected" :busy="busy" @change="(member, sections) => setMember(member.userId, member.permission as ProjectPermission, sections)" />
        </template>
        <UAlert v-else color="neutral" title="Проект больше недоступен" />
      </template>
    </UModal>
    <UModal v-model:open="transferOpen" title="Передать владение проектом" description="Проверьте, кто получит роль владельца.">
      <template #body>
        <p v-if="ownershipTransfer"><strong>{{ ownershipTransfer.name }}</strong> получит роль «Владелец». Ваша роль изменится на «Администратор».</p>
      </template>
      <template #footer>
        <UButton label="Отмена" color="neutral" variant="outline" @click="transferOpen = false" />
        <UButton label="Передать владение" @click="confirmOwnershipTransfer" />
      </template>
    </UModal>
  </section>
</template>

<style scoped>
.project-heading-actions{display:flex;gap:10px;align-items:center;flex-wrap:wrap;flex-shrink:0}
@media(max-width:700px){.project-heading-actions{width:100%}.project-heading-actions>:deep(*){flex:1;justify-content:center}}

.projects-workspace--spaces{display:flex;flex:1;flex-direction:column;min-width:0;min-height:0}
.projects-workspace--spaces>.projects-state,.projects-workspace--spaces>.projects-empty{margin:24px}
</style>

<script setup lang="ts">
import { useQuery, useQueryClient } from '@tanstack/vue-query'
import type { Project } from '~~/shared/types/projects'
import { projectProfile, projectStatuses } from '~~/shared/utils/project-workspace'
const props=defineProps<{projects:Project[]}>(),emit=defineEmits<{settings:[project:Project]}>()
const auth=useAuthStore(),client=useQueryClient()
const defaultSort = { value: 'created-desc', label: 'Создание · сначала новые', field: 'createdAt', direction: -1 } as const
const { search, status, view, folder, archived, favorites, year, sort } = toRefs(useSavedFilters('projects', {
  search: '', status: 'all', view: 'grid' as 'grid' | 'list', folder: 'all',
  archived: false as boolean, favorites: false as boolean, year: 'all', sort: String(defaultSort.value)
}))
const folderOpen=ref(false),folderName=ref(''),busy=ref(false),error=ref(''),target=ref<Project|null>(null),action=ref(''),folderTarget=ref('root')
const folders=useQuery({queryKey:computed(()=>['account',auth.user?.id,'project-folders']),queryFn:()=>sharedRequest<{id:string;name:string}[]>('/api/projects/folders'),retry:false})
const folderOptions=computed(()=>[{label:'Без папки',value:'root'},...(folders.data.value??[]).map(f=>({label:f.name,value:f.id}))])
const sortOptions = [
  defaultSort,
  { value: 'created-asc', label: 'Создание · сначала старые', field: 'createdAt', direction: 1 },
  { value: 'updated-desc', label: 'Обновление · сначала новые', field: 'updatedAt', direction: -1 },
  { value: 'updated-asc', label: 'Обновление · сначала старые', field: 'updatedAt', direction: 1 }
] satisfies { value: string; label: string; field: 'createdAt' | 'updatedAt'; direction: number }[]
const activeSort = computed(() => sortOptions.find(option => option.value === sort.value) ?? defaultSort)
const folderNames = computed(() => new Map(folders.data.value?.map(folder => [folder.id, folder.name])))
const statusLabels = new Map(projectStatuses.map(status => [status.value, status.label]))
const directoryRows = computed(() => props.projects.map(project => {
  const ownerName = project.members.find(member => member.userId === project.ownerId)?.fullName ?? ''
  const createdAt = new Date(project.createdAt)
  return {
    project,
    ownerName,
    searchableText: `${project.name} ${ownerName}`.toLowerCase(),
    status: projectProfile(project).status,
    year: createdAt.getFullYear(),
    createdAt: createdAt.getTime(),
    updatedAt: Date.parse(project.updatedAt)
  }
}))
const yearOptions = computed(() => {
  const years = [...new Set(directoryRows.value.map(row => row.year).filter(Number.isFinite))].sort((a, b) => b - a)
  return [
    { type: 'label' as const, label: 'Год создания' },
    { label: 'Все годы', value: 'all' },
    ...years.map(value => ({ label: String(value), value: String(value) }))
  ]
})
const activeYear = computed({
  get: () => yearOptions.value.some(option => option.value === year.value) ? year.value : 'all',
  set: (value: string) => { year.value = value }
})
const dateFormatter = new Intl.DateTimeFormat('ru-RU', { dateStyle: 'medium' })
const date = (value: string) => dateFormatter.format(new Date(value))
const rows = computed(() => {
  const query = search.value.toLowerCase().trim()
  const { field, direction } = activeSort.value
  const selectedYear = activeYear.value
  return directoryRows.value.filter(({ project, status: projectStatus, year, searchableText }) =>
    Boolean(project.profile?.archived) === archived.value &&
    (!favorites.value || project.favorite) &&
    (folder.value === 'all' || (project.folderId || 'root') === folder.value) &&
    (status.value === 'all' || projectStatus === status.value) &&
    (selectedYear === 'all' || year === Number(selectedYear)) &&
    searchableText.includes(query)
  ).sort((a, b) => direction * (a[field] - b[field]))
})
async function run(fn:()=>Promise<unknown>){if(busy.value)return;busy.value=true;error.value='';try{await fn();await Promise.all([client.invalidateQueries({queryKey:['account',auth.user?.id,'projects']}),folders.refetch()]);target.value=null;folderOpen.value=false;folderName.value=''}catch(e:any){error.value=e?.data?.message||'Не удалось сохранить';}finally{busy.value=false}}
function choose(p:Project,value:string){if(value==='rename'){emit('settings',p);return}target.value=p;action.value=value;folderTarget.value=p.folderId||'root';error.value=''}
function confirm(){const p=target.value;if(!p)return;void run(async()=>{const result=await sharedRequest<{id?:string}>(`/api/projects/${p.id}/workspace`,{method:'POST',body:{action:action.value,revision:action.value==='move'?undefined:p.revision,...(action.value==='move'?{data:{folderId:folderTarget.value==='root'?null:folderTarget.value}}:action.value==='archive'?{data:{archived:!archived.value}}:{})}});if(result.id)await navigateTo(`/projects/${result.id}`)})}
const titles:Record<string,string>={move:'Перенести в папку',duplicate:'Дублировать проект',archive:'Изменить архив проекта',delete:'Удалить проект'}
</script>
<template>
 <section class="directory">
  <div class="directory-toolbar"><UInput v-model="search" icon="i-lucide-search" placeholder="Найти проект или владельца" aria-label="Поиск проектов"/><USelect v-model="status" :items="[{label:'Все статусы',value:'all'},...projectStatuses]" aria-label="Статус проекта"/><UButton icon="i-lucide-folder-plus" label="Добавить папку" color="neutral" variant="outline" @click="folderOpen=true"/><UButton icon="i-lucide-grid-2x2" aria-label="Плитка" :variant="view==='grid'?'solid':'outline'" @click="view='grid'"/><UButton icon="i-lucide-list" aria-label="Список" :variant="view==='list'?'solid':'outline'" @click="view='list'"/></div>
  <div class="directory-folders">
    <USelect v-model="folder" :items="[{label:'Все папки',value:'all'},...folderOptions]" aria-label="Папка"/>
    <USelect
      v-model="activeYear"
      :items="yearOptions"
      icon="i-lucide-calendar-days"
      aria-label="Год создания проекта"
      :color="activeYear === 'all' ? 'neutral' : 'primary'"
      :variant="activeYear === 'all' ? 'outline' : 'soft'"
      :ui="{ content: 'min-w-40 rounded-xl', viewport: 'p-1.5', item: 'rounded-lg' }"
    />
    <USelect
      :model-value="activeSort.value"
      :items="sortOptions"
      icon="i-lucide-arrow-down-up"
      aria-label="Сортировка проектов"
      :ui="{ content: 'rounded-xl', viewport: 'p-1.5', item: 'rounded-lg' }"
      @update:model-value="sort = $event"
    />
    <UCheckbox v-model="favorites" label="Избранное"/>
    <UCheckbox v-model="archived" label="Архив"/>
    <small>Проектов: {{ rows.length }}</small>
  </div>
  <UAlert v-if="error" color="error" :description="error"/><UAlert v-if="folders.error.value" color="error" title="Не удалось загрузить папки" :actions="[{label:'Повторить',onClick:()=>folders.refetch()}]"/>
  <div class="project-cards" :class="{'as-list':view==='list'}">
    <article v-for="{ project: p, ownerName, status: projectStatus } in rows" :key="p.id">
      <NuxtLink :to="`/projects/${p.id}`">
        <img v-if="p.profile?.avatar" :src="p.profile.avatar" alt=""/>
        <UIcon v-else name="i-lucide-folder-kanban"/>
        <div class="project-name"><h2>{{p.favorite?'★ ':''}}{{p.name}}</h2><small>{{folderNames.get(p.folderId ?? '') || 'Без папки'}}</small></div>
        <UBadge color="neutral" variant="soft">{{statusLabels.get(projectStatus)}}</UBadge>
        <div>
          <small>{{ activeSort.field === 'createdAt' ? 'Создан' : 'Обновлён' }}</small>
          <time :datetime="p[activeSort.field]">{{ date(p[activeSort.field]) }}</time>
          <template v-if="p.profile?.startOn">
            <small class="mt-2">Начало проекта</small>
            <time :datetime="p.profile.startOn">{{ date(p.profile.startOn + 'T12:00:00') }}</time>
          </template>
        </div>
        <div><small>Владелец</small><span>{{ownerName || '—'}}</span></div>
      </NuxtLink>
      <UDropdownMenu :items="[{label:'Переименовать',icon:'i-lucide-pencil',disabled:p.permission==='viewer',onSelect:()=>choose(p,'rename')},{label:'Дублировать',icon:'i-lucide-copy',onSelect:()=>choose(p,'duplicate')},{label:'Перенести в папку',icon:'i-lucide-folder-input',onSelect:()=>choose(p,'move')},{label:archived?'Восстановить из архива':'В архив',icon:'i-lucide-archive',disabled:p.permission!=='owner',onSelect:()=>choose(p,'archive')},{label:'Удалить',icon:'i-lucide-trash',color:'error',disabled:p.permission!=='owner',onSelect:()=>choose(p,'delete')}]"><UButton icon="i-lucide-ellipsis" color="neutral" variant="ghost" :aria-label="`Настройки проекта ${p.name}`"/></UDropdownMenu>
    </article>
  </div>
  <p v-if="!rows.length" class="directory-empty">По выбранным условиям проектов нет.</p>
  <UModal v-model:open="folderOpen" title="Добавить папку" description="Папки и расположение проектов сохраняются для вашей учётной записи." :dismissible="!busy"><template #body><form class="space-y-4" @submit.prevent="run(()=>sharedRequest('/api/projects/folders',{method:'POST',body:{name:folderName}}))"><UInput v-model="folderName" placeholder="Название папки" aria-label="Название папки" :maxlength="120" required class="w-full"/><UAlert v-if="error" color="error" :description="error"/><UButton type="submit" label="Добавить" :loading="busy" :disabled="!folderName.trim()"/></form></template></UModal>
  <UModal :open="!!target" :title="titles[action]" :dismissible="!busy" @update:open="value=>{if(!value)target=null}"><template #body><div class="space-y-4"><p>{{target?.name}}</p><USelect v-if="action==='move'" v-model="folderTarget" :items="folderOptions" aria-label="Целевая папка" class="w-full"/><p v-if="action==='duplicate'">Будет создана копия обзора и состава участников. Задачи, договоры, вложения и финансовые данные остаются в исходном проекте.</p><p v-if="action==='delete'">Проект, его экономика и доска задач будут удалены. Это действие нельзя отменить.</p><UAlert v-if="error" color="error" :description="error"/><UButton :label="action==='delete'?'Удалить навсегда':'Подтвердить'" :color="action==='delete'?'error':'primary'" :loading="busy" @click="confirm"/></div></template></UModal>
 </section>
</template>
<style scoped>
.project-cards time { color: #475569 }
.directory{display:grid;gap:24px}.directory-toolbar,.directory-folders{display:flex;gap:12px;align-items:center;flex-wrap:wrap}.directory-toolbar>:first-child{flex:1;min-width:220px}.directory-folders small{margin-left:auto;color:#94a3b8}.project-cards{display:grid;grid-template-columns:repeat(auto-fill,minmax(290px,1fr));gap:20px}.project-cards article{border:1px solid #e2e8f0;border-radius:22px;background:#fff;position:relative;padding:24px}.project-cards article>:last-child{position:absolute;right:12px;top:12px}.project-cards a{display:flex;flex-direction:column;gap:18px}.project-cards img,.project-cards a>.iconify{height:48px;width:48px;object-fit:cover;border-radius:12px}.project-cards h2{font-size:20px;font-weight:600;padding-right:15px;overflow-wrap:anywhere}.project-cards small{display:block;font-size:12px;color:#94a3b8;margin-bottom:4px}.project-cards span{color:#475569}.project-cards.as-list{grid-template-columns:1fr}.as-list a{flex-direction:row;align-items:center;padding-right:30px}.as-list a>div{flex:1;min-width:0}.directory-empty{padding:50px;text-align:center;color:#94a3b8}@media(max-width:750px){.as-list a{flex-wrap:wrap}.as-list .project-name{min-width:65%}.project-cards article{padding:20px}}
</style>

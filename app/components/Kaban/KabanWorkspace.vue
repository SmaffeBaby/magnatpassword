<script setup lang="ts">
import WorkspaceBackground from '~/components/Layout/WorkspaceBackground.vue'
import { svgImageUrl } from '~~/shared/utils/media'
import { useKaban } from '~/composables/kaban/useKaban'
import WorkspaceSidebar from '~/components/Layout/WorkspaceSidebar.vue'
import PasswordHeader from '../PasswordPage/PasswordHeader.vue'
import KabanCategoryNav from './KabanCategoryNav.vue'
import KabanCategoryBrowser from './KabanCategoryBrowser.vue'
import type { KabanCategory } from '~~/shared/types/kaban'
import KabanTaskCard from './KabanTaskCard.vue'
import BoarLogo from '~/components/Brand/BoarLogo.vue'
import KabanTaskModal from './KabanTaskModal.vue'
import KabanHistorySettings from './KabanHistorySettings.vue'
import ProjectTasksPlanner from './ProjectTasksPlanner.vue'
import KabanTaskDirectory from './KabanTaskDirectory.vue'
import { projectTaskSection, projectTaskView } from '~~/shared/utils/project-task-planning'
import { groupKabanTasksByStage, type KabanBoardSort } from '~~/shared/utils/kaban-board-sort'

const { style: sidebarStyle } = useSidebarSize()
const props=defineProps<{projectId?:string; editorTask?:{id:string; edit:boolean}}>()
const emit=defineEmits<{ editorClosed:[] }>()
const c=reactive(useKaban(()=>props.projectId,{embedded:!!props.editorTask})),dragged=ref('')
const toast=useToast()
const editorStarted=ref(false)
watch([()=>c.data,()=>c.error],([data,error])=>{
 const request=props.editorTask
 if(!request||editorStarted.value||(!data&&!error))return
 const task=data?.tasks.find(item=>item.id===request.id)
 if(!task){
  toast.add({title:error||'Задача удалена или больше недоступна.',color:'error'})
  emit('editorClosed')
  return
 }
 editorStarted.value=true
 void c.openTask(task,undefined,request.edit&&task.canEdit&&!task.archived)
},{immediate:true})
watch(()=>c.editorOpen,open=>{if(props.editorTask&&editorStarted.value&&!open)emit('editorClosed')})
const route=useRoute(),router=useRouter()
const taskSection = computed(() => projectTaskSection(props.projectId ? route.query.view : undefined))
const activeView = computed(() => projectTaskView(taskSection.value.value))
const planner = computed(() => activeView.value === 'board' ? null : taskSection.value)
const taskList = computed(() => {
  const section = taskSection.value
  return section.value === 'mine' || section.value === 'all' ? section : null
})
const taskListBoards = computed(() => {
  const workspace = c.data
  return props.projectId && workspace && workspace.board.projectId === props.projectId
    ? [{ project: { id: props.projectId, name: c.workspaceName }, workspace }]
    : []
})
const {sortOrder} = toRefs(useSavedFilters(() => props.editorTask ? undefined : `kaban-sort:${props.projectId ?? 'legacy'}`, {sortOrder:'default' as KabanBoardSort}))
const sortOptions: { label: string; value: KabanBoardSort }[] = [
  { label: 'Порядок по умолчанию', value: 'default' },
  { label: 'Сначала ближайший срок', value: 'due-asc' },
  { label: 'Сначала самый поздний срок', value: 'due-desc' },
  { label: 'Сначала новые задачи', value: 'created-desc' },
  { label: 'Сначала старые задачи', value: 'created-asc' },
  { label: 'Недавно обновлённые', value: 'updated-desc' },
  { label: 'Давно обновлённые', value: 'updated-asc' },
  { label: 'Название от А до Я', value: 'title-asc' },
  { label: 'Название от Я до А', value: 'title-desc' }
]
const boardColumns = computed(() => {
  const byStage = groupKabanTasksByStage(c.tasks, sortOrder.value)
  return c.boardStages.map(stage => ({ stage, tasks: byStage.get(stage.id) ?? [] }))
})
watch(taskSection,()=>{c.setView('board')})
let consumingCreate=false
watch([()=>route.query.create,()=>c.displayData?.canEdit,()=>c.busy],async ([create,canEdit,busy])=>{
 if(!props.projectId||create!=='1'||!canEdit||busy||consumingCreate)return
 consumingCreate=true
 try{
  if(c.view!=='board')c.setView('board')
  await c.openTask()
  if(route.query.create==='1')await router.replace({query:{...route.query,create:undefined}})
 }finally{consumingCreate=false}
},{immediate:true})
async function createForDay(dueOn:string){
 if(!c.displayData?.canEdit||c.busy)return
 await c.openTask()
 if(c.draft&&!c.draft.id)c.draft.dueOn=dueOn
}
const boardElement=ref<HTMLElement|null>(null)
const boardPan=useKabanBoardPan(boardElement)
async function openStage(stageId:string){
 const target=await c.openStage(stageId)
 if(!target)return
 await nextTick()
 boardElement.value?.querySelector<HTMLElement>(`[data-kaban-stage="${CSS.escape(target)}"]`)?.scrollIntoView({block:'nearest',inline:'center',behavior:window.matchMedia('(prefers-reduced-motion: reduce)').matches?'auto':'smooth'})
}
const taskFormId=useId(),stageFormId=useId(),archiveTarget=ref<KabanCategory|null>(null)
const selected=computed(()=>c.categories.find(category=>category.id===c.selectedCategory))
const selectedParent=computed(()=>c.categories.find(category=>category.id===selected.value?.parentId))
const colors=['#64748b','#6366f1','#3b82f6','#10b981','#f59e0b','#ef4444','#a855f7']
function drop(stageId:string){const task=c.displayData?.tasks.find(task=>task.id===dragged.value);dragged.value='';if(task)void c.moveTask(task,stageId)}
let cancelPointerDrag: (()=>void)|undefined
function pointerDrag(event:PointerEvent,id:string){
 if(event.button!==0||c.busy)return
 cancelPointerDrag?.()
 const startX=event.clientX,startY=event.clientY,pointerId=event.pointerId
 const handle=event.currentTarget as HTMLElement
 let moved=false
 handle.setPointerCapture(pointerId)
 function move(next:PointerEvent){
  if(next.pointerId!==pointerId)return
  if(Math.hypot(next.clientX-startX,next.clientY-startY)>6){moved=true;dragged.value=id}
 }
 function cleanup(){
  window.removeEventListener('pointermove',move)
  window.removeEventListener('pointerup',finish)
  window.removeEventListener('pointercancel',cancel)
  if(handle.hasPointerCapture(pointerId))handle.releasePointerCapture(pointerId)
  dragged.value='';cancelPointerDrag=undefined
 }
 function cancel(){cleanup()}
 function finish(next:PointerEvent){
  if(next.pointerId!==pointerId)return
  const stageId=moved?document.elementFromPoint(next.clientX,next.clientY)?.closest<HTMLElement>('[data-kaban-stage]')?.dataset.kabanStage:undefined
  cleanup()
  const task=c.displayData?.tasks.find(task=>task.id===id)
  if(task&&stageId)void c.moveTask(task,stageId)
 }
 cancelPointerDrag=cleanup
 window.addEventListener('pointermove',move)
 window.addEventListener('pointerup',finish)
 window.addEventListener('pointercancel',cancel)
}
onBeforeUnmount(()=>cancelPointerDrag?.())
function notification(notification:{entryId:string|null;vaultId:string|null}){navigateTo({path:'/password',query:{...(notification.entryId?{entry:notification.entryId}:{}),...(notification.vaultId?{vault:notification.vaultId}:{})}})}
</script>
<template>
 <div :style="editorTask || projectId ? undefined : sidebarStyle" :class="editorTask ? 'contents' : ['vault-shell', 'kaban-shell', { 'project-kaban': projectId }]">
  <template v-if="!editorTask">
  <WorkspaceBackground v-if="!projectId" />
  <WorkspaceSidebar v-if="!projectId" v-model:vault-id="c.workspaceId" :open="c.mobileOpen" section="КАБАН">
   <nav class="vault-nav" aria-label="Задачи"><button title="Доска задач" :class="{selected:c.view==='board'&&c.selectedCategory==='all'&&!c.onlyMine&&!c.onlyOverdue}" @click="c.setView('board')"><UIcon name="i-lucide-columns-3"/>Доска задач<span class="nav-count">{{c.totalTasks.filter(task=>!task.archived).length}}</span></button><button title="Мои задачи" :class="{selected:c.onlyMine}" @click="c.setView('board');c.onlyMine=true"><UIcon name="i-lucide-user-round-check"/>Мои задачи</button><button title="Просроченные" :class="{selected:c.onlyOverdue}" @click="c.setView('board');c.onlyOverdue=true"><UIcon name="i-lucide-clock-alert"/>Просроченные</button><button title="Закрытые задачи" :class="{selected:c.view==='closed'}" @click="c.setView('closed')"><UIcon name="i-lucide-archive"/>Закрытые задачи<span class="nav-count">{{c.totalTasks.filter(task=>task.archived).length}}</span></button><button title="История изменений" :class="{selected:c.view==='history'}" @click="c.setView('history')"><UIcon name="i-lucide-history"/>История изменений</button></nav>
   <div class="sidebar-label category-label"><button type="button" class="kaban-sidebar-heading" title="Категории" @click="c.setView('categories')"><UIcon class="compact-category-icon" name="i-lucide-folder-tree"/>КАТЕГОРИИ</button><button v-if="c.canCategorize" aria-label="Создать категорию задач" @click="c.editCategory()"><UIcon name="i-lucide-plus"/></button></div>
   <KabanCategoryNav :categories="c.categories" :active="c.selectedCategory" :count="c.categoryCount" @select="c.chooseCategory"/>
   <div v-if="c.canCategorize" class="kaban-sidebar-actions"><button title="Добавить категорию" class="add-category" @click="c.editCategory()"><UIcon name="i-lucide-plus"/>Новая категория</button><button title="Добавить подкатегорию" class="add-category" :disabled="!c.categories.some(category=>!category.parentId)" @click="c.editCategory(undefined,selected?.parentId||selected?.id||c.categories.find(category=>!category.parentId)?.id||null)"><UIcon name="i-lucide-folder-plus"/>Новая подкатегория</button></div>
  </WorkspaceSidebar>
  <button v-if="c.mobileOpen" class="sidebar-scrim" aria-label="Закрыть меню" @click="c.mobileOpen=false"/>
  <main class="vault-main"><header v-if="!projectId" class="vault-topbar password-topbar"><PasswordHeader @toggle-menu="c.mobileOpen=!c.mobileOpen" @open-entry="notification"/></header>
   <div class="vault-content kaban-content"><UAlert v-if="!projectId" color="neutral" title="Старые доски хранилищ" description="Для новых задач откройте проект. В настройках существующей задачи можно выбрать «Перенести в проект»." :actions="[{label:'К доскам проектов',to:'/kaban'}]" class="mb-5"/>

    <div class="page-heading kaban-heading"><div class="kaban-heading-title"><span class="kaban-logo"><UIcon v-if="taskSection.value !== 'board'" :name="taskSection.icon" class="size-8"/><BoarLogo v-else/></span><div><h1>{{taskList?.label || planner?.label || (c.view==='closed'?'Закрытые задачи':c.view==='history'?'История изменений':c.view==='categories'?'Категории':'Кабан')}}<span class="title-dot">.</span></h1><p v-if="taskList">{{ c.workspaceName }}</p><p v-else-if="c.workspaceId==='all'||selected">{{c.workspaceId==='all'?(c.view==='categories'?'Категории всех доступных хранилищ':'Задачи из всех доступных хранилищ'):selected?`${selectedParent?.name?selectedParent.name+' / ':''}${selected.name}`:''}}</p></div></div><div class="heading-actions"><UButton v-if="planner" :to="{path:'/kaban',query:{view:activeView}}" :label="activeView==='calendar'?'Общий календарь':'Общая диаграмма Ганта'" icon="i-lucide-folder-kanban" color="neutral" variant="outline"/><UButton v-if="!taskList&&selected&&c.canCategorize" icon="i-lucide-pencil" color="neutral" variant="outline" label="Категория" @click="c.editCategory(selected)"/><UButton v-if="!taskList&&selected&&c.canCategorize" icon="i-lucide-archive" color="neutral" variant="outline" label="Закрыть категорию" :disabled="c.busy" @click="archiveTarget=selected"/><UButton v-if="!taskList&&!planner&&c.canEditStages&&(c.view==='board'||(projectId&&c.view==='categories'))" icon="i-lucide-settings-2" color="neutral" variant="outline" :label="projectId?'Стадии категорий':'Стадии'" :disabled="c.busy" @click="c.editStages"/><UButton v-if="projectId&&c.displayData?.canEdit&&c.view==='board'" icon="i-lucide-plus" label="Добавить задачу" :disabled="c.busy||c.loading" @click="c.openTask()"/></div></div>
    <UAlert v-if="c.error" color="error" :description="c.error" :actions="[{label:'Обновить доску',onClick:()=>c.load()}]" class="mb-5"/>
    <UAlert v-if="c.shared.error" color="error" :description="c.shared.error" class="mb-5"/>
    <div v-if="c.workspaceId==='all'&&c.view!=='categories'" class="kaban-board-picker"><p>Показаны задачи всех хранилищ. Выберите хранилище, чтобы открыть его доску отдельно.</p><div><button v-for="source in c.visibleSources" :key="source.id" @click="c.workspaceId=source.id"><img v-if="source.data.svg" :src="svgImageUrl(source.data.svg)" class="vault-display-image" alt=""/><UIcon v-else :name="source.id==='personal'?'i-lucide-user-round':'i-lucide-vault'"/><span><strong>{{source.name}}</strong><small>{{source.id==='personal'?'Личная доска':'Общая доска хранилища'}}</small></span><UIcon name="i-lucide-arrow-up-right"/></button></div></div>
    <p v-if="c.loading&&!c.displayData" class="kaban-loading" role="status">Загружаем доску…</p>
    <template v-else-if="taskList && c.displayData">
      <UAlert v-if="!c.displayData.canEdit" title="Доступ только для просмотра" color="neutral" class="mb-4"/>
      <KabanTaskDirectory :mode="taskList.value" :project-id="projectId" :boards="taskListBoards"/>
    </template>
    <KabanCategoryBrowser v-else-if="c.displayData&&c.view==='categories'" :categories="c.categories" :count="c.categoryCount" :can-create="c.canCreateCategories" :can-add-child="c.canAddSubcategory" @select="c.chooseCategory" @create="c.createCategory()" @create-child="c.createCategory"/>
    <template v-else-if="c.displayData&&c.view==='history'">
     <div class="kaban-history-toolbar"><p class="kaban-help">Все изменения задач, категорий, стадий и вложений. Время указано по Москве.</p><div class="kaban-history-actions"><KabanHistorySettings :key="c.workspaceId" :boards="c.workspaces.filter(item=>item.canManage).map(item=>({id:item.board.id,label:c.sourceName(item.board.id)}))" @changed="c.loadHistory()"/><UButton label="Обновить историю" icon="i-lucide-refresh-cw" color="neutral" variant="outline" :loading="c.historyLoading" @click="c.loadHistory()"/></div></div>
     <div class="kaban-history"><article v-for="event in c.history" :key="event.id"><SharedPersonAvatar :name="event.actor?.fullName||'Система'" :src="event.actor?.avatarUrl"/><div><strong>{{event.label}}</strong><p v-for="detail in event.details" :key="detail">{{detail}}</p><small>{{event.actor?.fullName||event.actor?.email||'Система'}} · {{new Intl.DateTimeFormat('ru-RU',{dateStyle:'medium',timeStyle:'short',timeZone:'Europe/Moscow'}).format(new Date(event.createdAt))}}</small></div></article><p v-if="!c.history.length&&!c.historyLoading" class="kaban-help">Изменений пока нет.</p></div><UButton v-if="c.historyBefore" label="Показать ещё" color="neutral" variant="outline" :loading="c.historyLoading" @click="c.loadHistory(true)"/>
    </template>
    <template v-else-if="c.displayData">
     <div class="kaban-toolbar"><UInput v-model="c.search" icon="i-lucide-search" placeholder="Найти задачу…" aria-label="Поиск задач" class="flex-1"/><UButton v-if="!projectId" color="neutral" :variant="c.onlyMine?'soft':'ghost'" label="Мои задачи" :aria-pressed="c.onlyMine" @click="c.onlyMine=!c.onlyMine"/><UButton v-if="!projectId" color="neutral" :variant="c.onlyOverdue?'soft':'ghost'" label="Просроченные" :aria-pressed="c.onlyOverdue" @click="c.onlyOverdue=!c.onlyOverdue"/><USelect v-if="activeView==='board'&&c.view==='board'" v-model="sortOrder" :items="sortOptions" icon="i-lucide-arrow-down-up" aria-label="Сортировка задач в колонках" class="w-full sm:w-64"/><UButton icon="i-lucide-refresh-cw" color="neutral" variant="ghost" aria-label="Обновить доску" :loading="c.loading" @click="c.load()"/></div>
     <UAlert v-if="!c.displayData.canEdit" title="Доступ только для просмотра" color="neutral" class="mb-4"/>
     <div v-if="c.workspaceId!=='all'&&c.view==='board'&&!planner&&!c.categoryOptions.length" class="kaban-onboarding"><UIcon name="i-lucide-folder-plus"/><strong>Начните с категории</strong><p>{{c.canCategorize?'Создайте собственную категорию Кабана и добавляйте в неё подкатегории. Категории паролей здесь не используются.':'Попросите администратора хранилища создать категорию или открыть доступ к существующей.'}}</p><UButton v-if="c.canCategorize" label="Создать категорию" icon="i-lucide-plus" @click="c.editCategory()"/></div>
     <div v-if="c.view==='closed'" class="kaban-closed-filters"><UFormField label="Закрыты с"><SharedDatePicker v-model="c.closedFrom" aria-label="Закрыты с" :max="c.closedUntil||undefined"/></UFormField><UFormField label="По"><SharedDatePicker v-model="c.closedUntil" aria-label="Закрыты по" :min="c.closedFrom||undefined"/></UFormField><UButton label="Сбросить период" color="neutral" variant="ghost" :disabled="!c.closedFrom&&!c.closedUntil" @click="c.closedFrom='';c.closedUntil=''"/><small>По дате закрытия · московское время</small></div><div v-if="c.view==='closed'" class="kaban-closed-grid"><KabanTaskCard v-for="task in c.closedTasks" :key="task.id" :task="task" :controller="c"/><p v-if="!c.closedTasks.length" class="kaban-help">За выбранный период закрытых задач нет.</p></div>
     <p v-if="c.view!=='closed'&&c.workspaceId==='all'&&!c.tasks.length" class="kaban-loading">Нет задач по выбранным условиям.</p>
     <ProjectTasksPlanner v-if="activeView !== 'board'" :filter-scope="`project:${props.projectId}`" :mode="activeView" :project-start-on="c.project?.profile?.startOn" :project-end-on="c.project?.profile?.endOn"
       :marker-projects="c.project ? [{ id: c.project.id, name: c.project.name, canEdit: c.displayData.canEdit }] : []" :tasks="c.planningTasks" :stages="c.planningStages" :categories="c.categories" :people="c.displayData.people" :category-contains="c.categoryContains" :can-create="c.displayData.canEdit" :can-reschedule="c.canOwn" :reschedule="c.rescheduleTask" :busy="c.busy" @open="(task, edit) => c.openTask(task, undefined, edit && task.canEdit)" @create="createForDay" />
     <div v-else-if="c.view!=='closed'" ref="boardElement" class="kaban-board" role="region" aria-label="Канбан-доска" tabindex="0"
       @pointerdown="boardPan.start" @pointermove="boardPan.move" @pointerup="boardPan.stop"
       @pointercancel="boardPan.stop" @lostpointercapture="boardPan.stop">
      <section v-for="{ stage, tasks } in boardColumns" :key="stage.id" :data-kaban-stage="stage.id" class="kaban-column" :class="{'is-drop-target':!!dragged}" @dragover.prevent @drop.prevent="drop(stage.id)">
       <header><span class="kaban-stage-dot" :style="{background:stage.color}"/><h2><button v-if="c.workspaceId==='all'" type="button" class="kaban-stage-link" :disabled="c.loading||c.busy" :aria-label="`Открыть доску: ${stage.name}`" @click="openStage(stage.id)">{{stage.name}}</button><template v-else>{{stage.name}}</template></h2><span class="kaban-column-count">{{tasks.length}}</span><UButton v-if="projectId&&c.workspaceId!=='all'&&c.displayData.canEdit&&c.view==='board'" size="xs" icon="i-lucide-plus" color="neutral" variant="ghost" :aria-label="`Добавить задачу: ${stage.name}`" :disabled="c.busy" @click="c.createTaskInStage(stage.id)"/></header>
       <div class="kaban-column-body"><KabanTaskCard v-for="task in tasks" :key="task.id" :task="task" :done="stage.done" :controller="c" @drag="dragged=$event" @pointer-drag="pointerDrag"/><p v-if="!tasks.length" class="kaban-column-empty">{{c.displayData.canEdit?'Перетащите задачу сюда или создайте новую':'Пока нет задач'}}</p></div>
      </section>
     </div>
    </template>
   </div>
  </main>
  </template>
  <p v-else-if="!editorStarted" class="sr-only" role="status">Загружаем задачу…</p>
  <KabanTaskModal :controller="c"/>
  <UModal v-model:open="c.stagesOpen" title="Стадии категорий" description="Категория может иметь собственные стадии. Подкатегории наследуют стадии родителя, пока не задан свой набор. Занятую стадию можно удалить после перемещения задач." :dismissible="!c.busy" :ui="{content:'sm:max-w-3xl'}"><template #body><form :id="stageFormId" class="kaban-stage-editor" @submit.prevent="c.saveStages"><UFormField label="Категория"><USelect :model-value="c.stageCategoryId || '__defaults__'" @update:model-value="c.stageCategoryId = $event === '__defaults__' ? '' : String($event)" :items="c.stageCategoryOptions.map(item => ({ ...item, value: item.value || '__defaults__' }))" class="w-full" :disabled="c.busy" /></UFormField><UCheckbox v-if="c.stageCategoryId && c.data?.categories.find(item=>item.id===c.stageCategoryId)?.stages" v-model="c.stageInherit" label="Вернуть наследование стадий" :disabled="c.busy" /><div v-for="(stage,index) in c.stageDraft" :key="stage.id" class="kaban-stage-edit-row"><UInput v-model="stage.name" :aria-label="`Название стадии ${index+1}`" :maxlength="60" required :disabled="c.busy" class="flex-1"/><input v-model="stage.color" type="color" :aria-label="`Цвет стадии ${index+1}`" :disabled="c.busy"/><UCheckbox v-model="stage.done" label="Готово" :disabled="c.busy"/><UButton type="button" icon="i-lucide-arrow-up" color="neutral" variant="ghost" :aria-label="`Поднять стадию ${index+1}`" :disabled="c.busy||index===0" @click="c.shiftStage(index,-1)"/><UButton type="button" icon="i-lucide-arrow-down" color="neutral" variant="ghost" :aria-label="`Опустить стадию ${index+1}`" :disabled="c.busy||index===c.stageDraft.length-1" @click="c.shiftStage(index,1)"/><UButton type="button" icon="i-lucide-trash-2" color="error" variant="ghost" :aria-label="`Удалить стадию ${stage.name}`" :disabled="c.busy||c.stageDraft.length<=1||c.stageCount(stage.id)>0" @click="c.stageDraft.splice(index,1)"/></div><UButton type="button" icon="i-lucide-plus" label="Добавить стадию" color="neutral" variant="outline" :disabled="c.busy||c.stageDraft.length>=12" @click="c.addStage"/><UAlert v-if="c.stageError" color="error" :description="c.stageError"/></form></template><template #footer><UButton label="Отмена" color="neutral" variant="outline" :disabled="c.busy" @click="c.stagesOpen=false"/><UButton type="submit" :form="stageFormId" label="Сохранить стадии" :loading="c.busy"/></template></UModal>
  <UModal v-model:open="c.categoryOpen" :title="c.categoryForm.id?'Изменить категорию':'Новая категория задач'" description="Своя категория Кабана. Можно сделать её подкатегорией другой категории." :dismissible="!c.structureBusy"><template #body><form :id="taskFormId" class="space-y-4" @submit.prevent="c.saveCategory"><UFormField v-if="!c.categoryForm.id" label="Хранилище" required><USelect v-model="c.categoryBoardId" :items="c.categoryBoardOptions" :disabled="c.structureBusy" class="w-full" aria-label="Хранилище категории"/></UFormField><UFormField label="Название" required><UInput v-model="c.categoryForm.name" :maxlength="60" required class="w-full"/></UFormField><UFormField label="Родительская категория"><USelect v-model="c.categoryParent" :items="c.parentOptions" class="w-full"/></UFormField><UFormField label="Цвет"><div class="flex gap-2"><button v-for="color in colors" :key="color" type="button" class="kaban-color-choice" :style="{background:color}" :aria-label="`Цвет ${color}`" :aria-pressed="c.categoryForm.color===color" @click="c.categoryForm.color=color"><UIcon v-if="c.categoryForm.color===color" name="i-lucide-check"/></button></div></UFormField><UAlert v-if="c.categoryError" color="error" :description="c.categoryError"/></form></template><template #footer><UButton label="Отмена" color="neutral" variant="outline" :disabled="c.structureBusy" @click="c.categoryOpen=false"/><UButton type="submit" :form="taskFormId" label="Сохранить категорию" :loading="c.structureBusy"/></template></UModal>
  <UModal :open="!!archiveTarget" title="Закрыть категорию?" description="Категория, её открытые подкатегории и задачи переместятся в «Закрытые задачи». Их можно восстановить." :dismissible="!c.busy" @update:open="value=>{if(!value)archiveTarget=null}"><template #body><p>{{archiveTarget?.name}}</p><UAlert v-if="c.error" color="error" :description="c.error"/></template><template #footer><UButton label="Отмена" color="neutral" variant="outline" :disabled="c.busy" @click="archiveTarget=null"/><UButton label="Закрыть категорию" :loading="c.busy" @click="async()=>{if(archiveTarget){await c.archiveCategory(archiveTarget,true);if(!c.error)archiveTarget=null}}"/></template></UModal>
 </div>
</template>

<style scoped>
.kaban-board { cursor: grab; }
.kaban-board.is-panning { cursor: grabbing; scroll-snap-type: none; scroll-behavior: auto; user-select: none; }
.kaban-board .kaban-task-card { cursor: default; }
.kaban-board:focus-visible { outline: 2px solid var(--ui-primary); outline-offset: 2px; }
.kaban-sidebar-heading{font:inherit;letter-spacing:inherit;text-align:left;cursor:pointer}
.category-label .kaban-sidebar-heading{font:inherit;letter-spacing:inherit}
.kaban-sidebar-heading:hover,.kaban-stage-link:hover{color:var(--ui-primary);text-decoration:underline;text-underline-offset:3px}
.kaban-stage-link{display:block;width:100%;text-align:left;font:inherit;overflow-wrap:anywhere}
</style>

<style scoped>
.project-kaban{display:block;background:transparent;min-height:0}.project-kaban .vault-main{margin:0;width:100%;min-height:0}.project-kaban .vault-content{padding:0;max-width:none}
</style>

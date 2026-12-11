import {useQueryClient} from '@tanstack/vue-query'
import {updateKabanTaskFeed,type KabanTaskFeed} from '~~/shared/utils/kaban-task-feed'
import { kabanCategoryStages, kabanProjectPlanningStages, kabanProjectStages, kabanTaskStage, kabanTaskScope } from '~~/shared/utils/kaban-stages'
import { kabanClosedInRange } from '~~/shared/utils/kaban-closed'
import { sourceEntries } from '~~/shared/utils/vault-sources'
import { projectSharedCards } from '~~/shared/utils/shared-card-sources'
import { storeToRefs } from 'pinia'
import type { KabanWorkspace, KabanTask, KabanStage, KabanFile, KabanCategory, KabanEvent } from '~~/shared/types/kaban'
import type { VaultSource } from '~~/shared/types/sharing'
import { kabanFileLimit, kabanOverdue, kabanCanEditPlanning, kabanBlockSummary, kabanTaskBody as taskBody } from '~~/shared/utils/kaban'
import { createId } from '~/utils/browser'
import { saveFile } from '~/utils/file-download'
import { dateLabel, todayDate } from '~~/shared/utils/subscriptions'

export function useKaban(projectId:()=>string|undefined=()=>undefined, {embedded=false}: {embedded?:boolean} = {}) {
 const route=useRoute(),router=useRouter()
 const deadlineToday=ref(todayDate())
 let openedLink=''
 const auth=useAuthStore(),vault=useVaultStore(),shared=useSharedVaultsStore(),filters=useFiltersStore(),toast=useToast()
 const queryClient=useQueryClient()
 const projects=useProjectsData()
 const project=computed(()=>projects.data.value?.find(item=>item.id===projectId()))
 const navigation=!embedded&&projectId()?useProjectKabanNavigation():null
 if(navigation)Object.assign(navigation.state.value,{projectId:projectId(),view:'board',selectedCategory:'all',onlyMine:false,onlyOverdue:false,canEdit:false,categories:[]})
 const {workspaceId:legacyWorkspaceId}=storeToRefs(filters)
 const workspaceId=computed({get:()=>projectId()?`project:${projectId()}`:legacyWorkspaceId.value,set:(value:string)=>{if(!projectId())legacyWorkspaceId.value=value}})
 const boardQuery=(id:string)=>new URLSearchParams(id.startsWith('project:')?{project:id.slice(8)}:{vault:id})
 const workspaces=ref<KabanWorkspace[]>([])
 const data=ref<KabanWorkspace|null>(null),loading=ref(false),busy=ref(false),error=ref(''),mobileOpen=ref(false)
 const view=navigation?toRef(navigation.state.value,'view'):ref<'board'|'closed'|'history'|'categories'>('board'),history=ref<KabanEvent[]>([]),historyBefore=ref<string|null>(null),historyLoading=ref(false)
 const selectedCategory=navigation?toRef(navigation.state.value,'selectedCategory'):ref('all'),search=ref(''),onlyMine=navigation?toRef(navigation.state.value,'onlyMine'):ref(false),onlyOverdue=navigation?toRef(navigation.state.value,'onlyOverdue'):ref(false)
 const taskSettings=ref(false),closedFrom=ref(''),closedUntil=ref('')
 const editorOpen=ref(false),draft=ref<KabanTask|null>(null),formError=ref(''),deleteOpen=ref(false)
 const files=ref<KabanFile[]>([]),filesLoading=ref(false),pendingFiles=shallowRef<{file:File;blockId?:string}[]>([]),preview=ref(''),previewName=ref('')
 const stageCategoryId=ref(''),stageInherit=ref(false)
 const stagesOpen=ref(false),stageDraft=ref<KabanStage[]>([]),stageRevision=ref(0),stageError=ref('')
 const categoryOpen=ref(false),categoryError=ref(''),categoryForm=reactive({id:'',name:'',parentId:null as string|null,color:'#6366f1',revision:0})
 const categoryBoardId=ref('')
 const categoryWorkspace=computed(()=>data.value?.board.id===categoryBoardId.value?data.value:workspaces.value.find(item=>item.board.id===categoryBoardId.value))
 const categoryBoardOptions=computed(()=>[...new Map([...workspaces.value,...(data.value?[data.value]:[])].map(item=>[item.board.id,item])).values()].filter(item=>item.canEdit).map(item=>({label:item.board.projectId?projects.data.value?.find(p=>p.id===item.board.projectId)?.name||'Проект':sources.value.find(source=>source.id===(item.board.vaultId||'personal'))?.name||'Хранилище',value:item.board.id})))
 const canCreateCategories=computed(()=>categoryBoardOptions.value.length>0)
 let generation=0,editorSession=0,requestNumber=0,timer:ReturnType<typeof setInterval>|undefined
 const sources=computed<VaultSource[]>(()=>[{id:'personal',name:vault.data.name||'Личное',data:vault.data},...shared.groups.map(group=>({id:group.id,name:group.name,data:group.data}))])
 const currentSource=computed(()=>sources.value.find(source=>source.id===workspaceId.value))
 const visibleSources=computed(()=>workspaceId.value==='all'?sources.value.filter(source=>(view.value==='history'?totalTasks.value:tasks.value).some(task=>task.locations.some(location=>(location.vaultId||'personal')===source.id))):sources.value.filter(source=>source.id===workspaceId.value))
 const workspaceName=computed(()=>projectId()?project.value?.name||'Проект':workspaceId.value==='all'?'Старые доски':currentSource.value?.name||'Хранилище')
 const sourceName=(boardId:string)=>{const board=workspaces.value.find(item=>item.board.id===boardId)?.board;if(board?.projectId)return projects.data.value?.find(p=>p.id===board.projectId)?.name||'Проект';if(!board)return 'Хранилище';return sources.value.find(source=>source.id===(board?.vaultId||'personal'))?.name||'Хранилище'}
 const displayData=computed<KabanWorkspace|null>(()=>{
  if(workspaceId.value!=='all')return data.value
  if(!workspaces.value.length)return null
  const first=workspaces.value[0]!
  const allTasks=workspaces.value.flatMap(item=>item.tasks).filter(task=>selectedCategory.value==='all'||categoryContains(selectedCategory.value,task.categoryIds,task.boardId))
  return {...first,canEdit:workspaces.value.some(item=>item.canEdit),canManage:false,
   board:{...first.board,stages:workspaces.value.flatMap(item=>item.board.stages.map(stage=>({...stage,name:sourceName(item.board.id)+' · '+stage.name})))},
   tasks:[...new Map(allTasks.map(task=>[task.id,task])).values()],
   categories:workspaces.value.flatMap(item=>item.categories.map(category=>({...category,boardId:item.board.id}))),
   people:[...new Map(workspaces.value.flatMap(item=>item.people).map(person=>[person.id,person])).values()]}
 })
 const categories=computed(()=>(displayData.value?.categories.filter(category=>!category.archived)??[]).map(category=>workspaceId.value==='all'?{...category,id:category.boardId+':'+category.id,parentId:category.parentId?category.boardId+':'+category.parentId:null,name:sourceName(category.boardId!)+' · '+category.name}:category))
 const categoryOptions=computed(()=>(data.value?.categories.filter(category=>!category.archived)??[]).map(category=>({label:category.name,value:category.id})))
 const canCategorize=computed(()=>(workspaceId.value!=='all'||editorOpen.value)&&!!data.value?.canEdit)
 const structureBusy=computed(()=>busy.value||vault.busy||shared.busy||shared.loading)
 const canEdit=computed(()=>!!data.value?.canEdit&&!busy.value)
 const message=(failure:any)=>failure?.data?.message||failure?.message||'Не удалось загрузить доску.'
 let activeLoad:{key:string;promise:Promise<void>}|null=null
 function load(quiet=false):Promise<void>{
  if(!vault.unlocked||!auth.user)return Promise.resolve()
  const key=`${generation}:${workspaceId.value}:${sources.value.map(source=>source.id).join(',')}`
  if(activeLoad?.key===key)return activeLoad.promise
  const request={key,promise:loadBoard(quiet)};activeLoad=request
  void request.promise.finally(()=>{if(activeLoad===request)activeLoad=null})
  return request.promise
 }
 async function loadBoard(quiet=false){
  if(!vault.unlocked||!auth.user)return
  const attempt=generation,id=workspaceId.value,request=++requestNumber
  const oldSaved=draft.value?data.value?.tasks.find(task=>task.id===draft.value?.id):null
  const syncDraft=editorOpen.value&&!taskSettings.value&&!!oldSaved&&!!draft.value&&!pendingFiles.value.length&&JSON.stringify(taskBody(oldSaved,draft.value?.scopeCategoryId))===JSON.stringify(taskBody(draft.value))
  const session=editorSession
  if(!quiet)loading.value=true
  try{const ids=id==='all'?sources.value.map(source=>source.id):[id];const results=await Promise.all(ids.map(vault=>sharedRequest<KabanWorkspace>('/api/kaban?'+boardQuery(vault))));if(attempt===generation&&request===requestNumber){for(const workspace of results)if(workspace.board.projectId)queryClient.setQueriesData<KabanTaskFeed>({queryKey:['account',auth.user?.id,'kaban-project-tasks']},feed=>updateKabanTaskFeed(feed,workspace));workspaces.value=results;data.value=results.find(item=>item.board.id===draft.value?.boardId)||results[0]||null;error.value='';
   if(syncDraft&&session===editorSession&&!taskSettings.value&&draft.value&&oldSaved&&!pendingFiles.value.length&&JSON.stringify(taskBody(oldSaved,draft.value?.scopeCategoryId))===JSON.stringify(taskBody(draft.value))){
    const current=results.flatMap(item=>item.tasks).find(task=>task.id===draft.value?.id)
    if(current){draft.value=JSON.parse(JSON.stringify({...current,scopeCategoryId:draft.value?.scopeCategoryId,stageId:kabanTaskStage(current,draft.value?.scopeCategoryId)}));const loaded=await sharedRequest<KabanFile[]>(`/api/kaban/tasks/${current.id}/files`);if(attempt===generation&&session===editorSession)files.value=loaded}
    else{closeEditor();error.value='Задача удалена или больше недоступна.'}
   }
   void openLinkedTask();if(view.value==='history')void loadHistory()}}
  catch(failure){if(attempt===generation&&request===requestNumber){data.value=null;workspaces.value=[];error.value=message(failure)}}
  finally{if(attempt===generation&&request===requestNumber){loading.value=false}}
 }
 function clearPreview(){if(preview.value)URL.revokeObjectURL(preview.value);preview.value='';previewName.value=''}
 function closeEditor(){if(!busy.value){if(!embedded&&route.query.task)void router.replace({query:{...route.query,task:undefined,editTask:undefined}});editorOpen.value=false;editorSession++;draft.value=null;files.value=[];pendingFiles.value=[];clearPreview()}}
 async function openTask(task?:KabanTask,stageId?:string,settings=false,categoryId?:string){
  if(task&&workspaceId.value==='all')data.value=workspaces.value.find(item=>item.board.id===task.boardId)||null
  if(!task&&workspaceId.value==='all'&&selectedCategory.value.includes(':'))data.value=workspaces.value.find(item=>item.board.id===selectedCategory.value.split(':')[0])||data.value
  if(!data.value)return
  editorSession++;const session=editorSession,attempt=generation
  const selectedScope=selectedCategory.value==='all'?undefined:workspaceId.value==='all'?selectedCategory.value.slice(selectedCategory.value.indexOf(':')+1):selectedCategory.value
  const scope=task?kabanTaskScope(data.value,task.categoryIds,selectedScope):categoryId??selectedScope
  draft.value=task?JSON.parse(JSON.stringify({...task,scopeCategoryId:scope,stageId:kabanTaskStage(task,scope)})):{id:'',boardId:data.value.board.id,stageId:stageId||kabanCategoryStages(data.value,scope)[0]!.id,creatorId:auth.user!.id,participantIds:[],closerIds:[],locations:[],canEdit:true,categoryIds:scope?[scope]:[],revision:0,createdAt:new Date().toISOString(),closedAt:null,updatedAt:new Date().toISOString(),fileCount:0,archived:false,title:'',description:'',dueOn:'',todos:[]}
  taskSettings.value=!task||settings
  if(!task)draft.value!.blocks=[{id:createId(),type:'description',title:'Описание',value:''},{id:createId(),type:'todo',title:'To-do список',items:[]},{id:createId(),type:'files',title:'Файлы и фотографии'}]
  editorOpen.value=true;formError.value='';files.value=[];filesLoading.value=false;pendingFiles.value=[];clearPreview()
  if(task){filesLoading.value=true;try{const result=await sharedRequest<KabanFile[]>(`/api/kaban/tasks/${task.id}/files`);if(session===editorSession&&attempt===generation)files.value=result}catch(failure){if(session===editorSession&&attempt===generation)formError.value=message(failure)}finally{if(session===editorSession&&attempt===generation)filesLoading.value=false}}
 }
 function createTaskInStage(stageId:string){
  const compatible = categories.value.filter(category => kabanCategoryStages(data.value, category.id).some(stage => stage.id === stageId))
  const selected = compatible.find(category => category.id === selectedCategory.value)
  const category = selected
   ?? compatible.find(item => item.parentId === selectedCategory.value)
   ?? compatible.find(item => item.stages?.some(stage => stage.id === stageId))
   ?? compatible[0]
  void openTask(undefined, stageId, false, category?.id)
 }
 async function changeDraftVault(id:string){
  if(!draft.value||draft.value.id||busy.value)return
  busy.value=true;const attempt=generation
  try{const result=workspaces.value.find(item=>(item.board.vaultId||'personal')===id)||await sharedRequest<KabanWorkspace>('/api/kaban?'+boardQuery(id));if(attempt!==generation)return;data.value=result;Object.assign(draft.value!,{boardId:result.board.id,stageId:result.board.stages[0]!.id,categoryIds:[],participantIds:[],closerIds:[],canEdit:result.canEdit})}catch(failure){if(attempt===generation)formError.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 function chooseFiles(event:Event,blockId?:string){
  const input=event.target as HTMLInputElement,chosen=Array.from(input.files??[]);formError.value=''
  if(chosen.some(file=>!file.size||file.size>kabanFileLimit)){formError.value='Выберите непустые файлы размером до 20 МБ.';input.value='';return}
  if(files.value.length+pendingFiles.value.length+chosen.length>20){formError.value='К задаче можно прикрепить до 20 файлов.';input.value='';return}
  pendingFiles.value=[...pendingFiles.value,...chosen.map(file=>({file,blockId}))];input.value=''
 }
 async function saveTask(options?:{keepOpen?:boolean}){
  if(!draft.value||!data.value?.canEdit||busy.value)return
  formError.value=''
  if(draft.value.blocks){const summary=kabanBlockSummary(draft.value.blocks);if(summary.description.length>20000||summary.todos.length>100){formError.value='В задаче может быть до 20 000 символов описания и 100 пунктов списков дел.';return}Object.assign(draft.value,summary)}
  if(!draft.value.title.trim()||!draft.value.categoryIds.length){formError.value='Укажите название и категорию задачи.';return}
  const task=JSON.parse(JSON.stringify(draft.value)) as KabanTask,attempt=generation
  busy.value=true
  try{
   const result=await sharedRequest<{id:string}>(task.id?`/api/kaban/tasks/${task.id}`:'/api/kaban/tasks',{method:task.id?'PUT':'POST',body:taskBody(task)})
   if(attempt!==generation)return
   draft.value={...task,id:result.id,revision:task.revision+1}
   await load();if(attempt!==generation)return
   const saved=data.value?.tasks.find(item=>item.id===result.id)
   if(!saved)throw Error('Задача сохранена. Обновите доску для продолжения.')
   draft.value=JSON.parse(JSON.stringify(saved))
   while(pendingFiles.value.length){const file=pendingFiles.value[0]!,body=new FormData();body.append('file',file.file);if(file.blockId)body.append('blockId',file.blockId);const uploaded=await sharedRequest<KabanFile>(`/api/kaban/tasks/${result.id}/files`,{method:'POST',body});if(attempt!==generation)return;files.value.push(uploaded);pendingFiles.value=pendingFiles.value.slice(1)}
   await load();if(attempt!==generation)return
   if(options?.keepOpen){const updated=data.value?.tasks.find(item=>item.id===result.id);if(updated)draft.value=JSON.parse(JSON.stringify({...updated,scopeCategoryId:draft.value?.scopeCategoryId,stageId:kabanTaskStage(updated,draft.value?.scopeCategoryId)}))}else{editorOpen.value=false;editorSession++;draft.value=null;clearPreview()}toast.add({title:'Задача сохранена',color:'success'})
  }catch(failure){if(attempt===generation)formError.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 async function rescheduleTask(task:KabanTask,startOn:string,dueOn:string){
  if(!canOwn(task)||busy.value||task.archived)throw new Error('Даты может менять только создатель открытой задачи с правом редактирования.')
  const scope=kabanTaskScope(data.value,task.categoryIds),attempt=generation
  busy.value=true
  try{
   await sharedRequest(`/api/kaban/tasks/${task.id}`,{method:'PUT',body:taskBody({...task,startOn,dueOn},scope)})
   await activeLoad?.promise
   if(attempt===generation)await load(true)
  }catch(failure){
   if(attempt===generation)await load(true)
   throw new Error(message(failure))
  }finally{if(attempt===generation)busy.value=false}
 }
 async function moveTask(task:KabanTask,stageId:string){
  const selected=selectedCategory.value==='all'?undefined:workspaceId.value==='all'?selectedCategory.value.slice(selectedCategory.value.indexOf(':')+1):selectedCategory.value
  const source=workspaces.value.find(w=>w.board.id===task.boardId)||data.value
  const scope=kabanTaskScope(source,task.categoryIds,selected)
  if(!task.canEdit||busy.value||kabanTaskStage(task,scope)===stageId)return
  const target=workspaces.value.find(item=>item.board.stages.some(stage=>stage.id===stageId))
  if(target&&target.board.id!==task.boardId){if(!canOwn(task)){error.value='Перемещать задачу между хранилищами может только её создатель.';return}await openTask(task);openLocation();targetVaultId.value=target.board.vaultId||'personal';locationMove.value=true;return}
  if(source?.board.projectId&&!kabanCategoryStages(source,scope).some(stage=>stage.id===stageId)){
   error.value='Эта стадия относится к другой категории. Сменить категорию можно в настройках задачи.'
   return
  }
  const attempt=generation;busy.value=true
  try{await sharedRequest(`/api/kaban/tasks/${task.id}`,{method:'PUT',body:taskBody({...task,stageId,scopeCategoryId:scope})});if(attempt===generation)await load()}
  catch(failure){if(attempt===generation){await load(true);if(attempt===generation)error.value=message(failure)}}finally{if(attempt===generation)busy.value=false}
 }
 async function removeTask(){
  if(!draft.value?.id||!canEdit.value)return
  const task=draft.value,attempt=generation;busy.value=true
  try{await sharedRequest(`/api/kaban/tasks/${task.id}`,{method:'DELETE',body:{boardId:task.boardId,revision:task.revision}});if(attempt===generation){deleteOpen.value=false;editorOpen.value=false;draft.value=null;clearPreview();await load()}}
  catch(failure){if(attempt===generation)formError.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 async function openFile(file:KabanFile,show=false){
  if(!draft.value?.id)return
  const attempt=generation,session=editorSession
  try{const blob=await sharedRequest<Blob>(`/api/kaban/tasks/${draft.value.id}/files/${file.id}${show?'?preview=1':''}`,{responseType:'blob'});if(attempt!==generation||session!==editorSession)return;if(show){clearPreview();preview.value=URL.createObjectURL(new Blob([blob],{type:file.type}));previewName.value=file.name}else await saveFile(blob,file.name)}catch(failure){if(attempt===generation&&session===editorSession)formError.value=message(failure)}
 }
 async function removeFile(file:KabanFile){
  if(!draft.value?.id||!canEdit.value)return
  const attempt=generation;busy.value=true
  try{await sharedRequest(`/api/kaban/tasks/${draft.value.id}/files/${file.id}`,{method:'DELETE'});if(attempt===generation){files.value=files.value.filter(item=>item.id!==file.id);await load()}}catch(failure){if(attempt===generation)formError.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 const canEditCategoryStages = (board: KabanWorkspace | null) => !!(board?.canManage || (board?.board.projectId && board.canEdit))
 const canEditStages = computed(() => !!displayData.value?.canManage || (workspaceId.value !== 'all' && canEditCategoryStages(displayData.value) && categories.value.length > 0))
 const stageCategoryOptions = computed(() => {
  const board = data.value
  if (!board || !canEditCategoryStages(board)) return []
  const options = board.categories.filter(category => !category.archived).map(category => {
   const parent = board.categories.find(item => item.id === category.parentId)
   return { label: parent ? `${parent.name} / ${category.name}` : category.name, value: category.id }
  })
  return board.canManage ? [{label:'Стандартные стадии доски',value:''}, ...options] : options
 })
 function fillStageDraft(){if(!data.value)return;const category=data.value.categories.find(c=>c.id===stageCategoryId.value);stageDraft.value=JSON.parse(JSON.stringify(kabanCategoryStages(data.value,category?.id)));stageRevision.value=category?.revision??data.value.board.revision;stageInherit.value=false;stageError.value=''}
 watch(stageCategoryId,fillStageDraft)
 function editStages(){
  let selected = selectedCategory.value === 'all' ? '' : selectedCategory.value
  if(workspaceId.value==='all'&&selected.includes(':')){
   const [boardId, categoryId] = selected.split(':')
   data.value=workspaces.value.find(board=>board.board.id===boardId)||data.value
   selected=categoryId??''
  }
  const option = stageCategoryOptions.value.find(item => item.value === selected) ?? stageCategoryOptions.value[0]
  if (!option) return
  stageCategoryId.value = option.value
  fillStageDraft()
  stagesOpen.value = true
 }
 function addStage(){if(stageDraft.value.length<12)stageDraft.value.push({id:createId(),name:'Новая стадия',color:'#64748b',done:false})}
 function shiftStage(index:number,delta:number){const target=index+delta;if(target<0||target>=stageDraft.value.length)return;const [item]=stageDraft.value.splice(index,1);stageDraft.value.splice(target,0,item!)}
 const affectedStageCategories = computed(() => {
  const affected = new Set<string>()
  if (stageCategoryId.value) affected.add(stageCategoryId.value)
  for (const parent of affected) {
   for (const category of data.value?.categories ?? []) {
    if (category.parentId === parent && !category.stages) affected.add(category.id)
   }
  }
  return affected
 })
 const stageCount = (id:string) => data.value?.tasks.filter(task => stageCategoryId.value
  ? task.categoryIds.some(categoryId => affectedStageCategories.value.has(categoryId) && kabanTaskStage(task, categoryId) === id)
  : task.stageId === id || Object.values(task.categoryStageIds || {}).includes(id)).length ?? 0
 async function saveStages(){
  if(!data.value||busy.value||!stageCategoryOptions.value.some(option=>option.value===stageCategoryId.value))return
  const attempt=generation;busy.value=true;stageError.value=''
  try{await sharedRequest(`/api/kaban/boards/${data.value.board.id}/stages`,{method:'PUT',body:{revision:stageRevision.value,stages:stageDraft.value,...(stageCategoryId.value?{categoryId:stageCategoryId.value,inherit:stageInherit.value}:{})}});await activeLoad?.promise;if(attempt===generation){stagesOpen.value=false;await load()}}catch(failure){if(attempt===generation)stageError.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 const categoryContains=(id:string,ids:string[],boardId?:string)=>{
  let localId=id,board=data.value
  if(workspaceId.value==='all'){const split=id.indexOf(':');if(split<0)return false;const selectedBoard=id.slice(0,split);if(boardId!==selectedBoard)return false;localId=id.slice(split+1);board=workspaces.value.find(item=>item.board.id===boardId)||null}
  return ids.includes(localId)||!!board?.categories.some(category=>category.parentId===localId&&ids.includes(category.id))
 }
 const searchText = computed(() => search.value.trim().toLowerCase())
 const matchesSearch = (task: KabanTask) => {
  const query = searchText.value
  if (!query) return true
  const blocks = task.blocks?.map(block => block.title + ('value' in block ? ' ' + block.value : '')).join(' ') ?? ''
  return `${task.title} ${task.description} ${blocks}`.toLowerCase().includes(query)
 }
 const planningTasks=computed(()=>displayData.value?.tasks.filter(task=>!task.archived&&matchesSearch(task))??[])
 const tasks=computed(()=>displayData.value?.tasks.filter(task=>task.archived===(view.value==='closed')&&(view.value!=='closed'||kabanClosedInRange(task.closedAt,closedFrom.value,closedUntil.value))&&(selectedCategory.value==='all'||categoryContains(selectedCategory.value,task.categoryIds,task.boardId))&&(!onlyMine.value||task.creatorId===auth.user?.id||task.participantIds.includes(auth.user?.id??''))&&(!onlyOverdue.value||kabanOverdue(task,displayData.value?.board.stages.find(stage=>stage.id===task.stageId)?.done))&&matchesSearch(task)).map(task=>{const category=selectedCategory.value==='all'?undefined:(workspaceId.value==='all'?selectedCategory.value.slice(selectedCategory.value.indexOf(':')+1):selectedCategory.value);return category?{...task,stageId:kabanTaskStage(task,kabanTaskScope(workspaces.value.find(w=>w.board.id===task.boardId)||data.value,task.categoryIds,category))}:task})??[])
 const closedTasks=computed(()=>[...tasks.value].sort((a,b)=>(b.closedAt||'').localeCompare(a.closedAt||'')))
 const taskStamp=(value:string)=>new Intl.DateTimeFormat('ru-RU',{dateStyle:'medium',timeStyle:'short',timeZone:'Europe/Moscow'}).format(new Date(value))
 const totalTasks=computed(()=>[...new Map(workspaces.value.flatMap(item=>item.tasks).map(task=>[task.id,task])).values()])
 const planningStages = computed(() => data.value?.board.projectId
  ? kabanProjectPlanningStages(data.value)
  : displayData.value?.board.stages ?? [])
 const boardStages=computed(()=>{
  if(workspaceId.value==='all')return displayData.value?.board.stages.filter(stage=>tasks.value.some(task=>task.stageId===stage.id))||[]
  const category=selectedCategory.value==='all'?undefined:selectedCategory.value
  const workspace=data.value
  if (workspace?.board.projectId) {
   const stages = kabanProjectStages(workspace, tasks.value, category)
   const nameCounts = new Map<string, number>()
   for (const stage of stages) nameCounts.set(stage.name, (nameCounts.get(stage.name) ?? 0) + 1)
   return stages.map(stage => {
    const owner = nameCounts.get(stage.name)! > 1 && workspace.categories.find(item => item.stages?.some(definition => definition.id === stage.id))
    return owner ? { ...stage, name: `${owner.name} · ${stage.name}` } : stage
   })
  }
  const base=kabanCategoryStages(workspace,category)
  const extras=workspace?.board.stages.filter(stage=>!base.some(s=>s.id===stage.id)&&tasks.value.some(task=>task.stageId===stage.id))||[]
  return [...base,...extras.map(stage=>{const owner=workspace?.categories.find(c=>c.stages?.some(s=>s.id===stage.id));return owner?{...stage,name:owner.name+' · '+stage.name}:stage})]
 })
 const canComplete=(task:KabanTask)=>task.canEdit&&(task.creatorId===auth.user?.id||task.closerIds.includes(auth.user?.id||''))
 const canOwn=(task:KabanTask)=>task.canEdit&&kabanCanEditPlanning(auth.user?.id,task)
 const taskSourceNames=(task:KabanTask)=>task.locations.map(location=>location.projectId?projects.data.value?.find(p=>p.id===location.projectId)?.name||'Проект':sources.value.find(source=>source.id===(location.vaultId||'personal'))?.name||'Хранилище').join(' · ')
 const passwordEntries=computed(()=>sourceEntries(projectSharedCards(sources.value,shared.cards)))
 const passwordOptions=computed(()=>passwordEntries.value.map(entry=>({label:entry.title+' · '+entry.vaultName,value:entry.vaultId+'/'+entry.id})))
 const passwordEntry=(vaultId:string,entryId:string)=>passwordEntries.value.find(entry=>entry.id===entryId&&(entry.vaultIds||[entry.vaultId]).includes(vaultId))
 const peopleOptions=computed(()=>data.value?.people.filter(person=>data.value?.eligibleIds.includes(person.id)).map(person=>({label:person.fullName||person.email,value:person.id}))??[])
 const person=(id:string)=>displayData.value?.people.find(person=>person.id===id)
 const categoryCount=(category:KabanCategory)=>new Set(workspaces.value.flatMap(item=>item.tasks).filter(task=>!task.archived&&categoryContains(category.id,task.categoryIds,task.boardId)).map(task=>task.id)).size
 function editCategory(category?:KabanCategory,parentId:string|null=null){if(!canCategorize.value)return;categoryBoardId.value=data.value!.board.id;Object.assign(categoryForm,{id:category?.id||'',name:category?.name||'',color:category?.color||'#6366f1',parentId:category?.parentId??parentId,revision:category?.revision??0});categoryError.value='';categoryOpen.value=true}
 const canAddSubcategory=(category:KabanCategory)=>categoryBoardOptions.value.some(option=>option.value===(category.boardId||data.value?.board.id))
 function createCategory(parent?:KabanCategory){
  const boardId=parent?(parent.boardId||data.value?.board.id):categoryBoardOptions.value[0]?.value
  if(!boardId||!categoryBoardOptions.value.some(option=>option.value===boardId))return
  categoryBoardId.value=boardId
  const parentId=parent?(parent.id.startsWith(boardId+':')?parent.id.slice(boardId.length+1):parent.id):null
  Object.assign(categoryForm,{id:'',name:'',color:parent?.color||'#6366f1',parentId,revision:0})
  categoryError.value='';categoryOpen.value=true
 }
 const categoryParent=computed({get:()=>categoryForm.parentId||'none',set:(id:string)=>{categoryForm.parentId=id==='none'?null:id}})
 const parentOptions=computed(()=>[{label:'Основная категория',value:'none'},...(categoryWorkspace.value?.categories.filter(category=>!category.archived)??[]).filter(category=>!category.parentId&&category.id!==categoryForm.id).map(category=>({label:category.name,value:category.id}))])
 watch(categoryBoardId,()=>{if(categoryForm.parentId&&!parentOptions.value.some(option=>option.value===categoryForm.parentId))categoryForm.parentId=null})
 async function saveCategory(){
  const workspace=categoryWorkspace.value
  if(!workspace?.canEdit||busy.value)return
  if(!categoryForm.name.trim()){categoryError.value='Укажите название категории.';return}
  const attempt=generation;busy.value=true;categoryError.value=''
  try{const form=categoryForm,boardId=workspace.board.id;const result=await sharedRequest<{id:string}>(form.id?`/api/kaban/categories/${encodeURIComponent(form.id)}`:'/api/kaban/categories',{method:form.id?'PUT':'POST',body:{boardId,revision:form.revision,data:{name:form.name,color:form.color,parentId:form.parentId}}});if(attempt===generation){await load();if(attempt!==generation)return;categoryOpen.value=false;selectedCategory.value=view.value==='categories'?'all':workspaceId.value==='all'?boardId+':'+result.id:result.id;if(draft.value?.boardId===boardId)draft.value.categoryIds=[result.id]}}
  catch(failure){if(attempt===generation)categoryError.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 function chooseCategory(id:string){selectedCategory.value=id;view.value='board';mobileOpen.value=false}
 async function openStage(stageId:string){
  const task=tasks.value.find(task=>task.stageId===stageId)
  const workspace=task&&workspaces.value.find(item=>item.board.id===task.boardId)
  if(!task||!workspace)return
  const selected=selectedCategory.value==='all'?undefined:workspaceId.value==='all'?selectedCategory.value.slice(selectedCategory.value.indexOf(':')+1):selectedCategory.value
  const categoryId=kabanTaskScope(workspace,task.categoryIds,selected)
  const target=workspace.board.vaultId||'personal',accountId=auth.user?.id
  if(workspaceId.value!==target){workspaceId.value=target;await nextTick();await load()}
  if(auth.user?.id!==accountId||workspaceId.value!==target||!data.value)return
  setView('board');search.value=''
  if(categoryId&&data.value.categories.some(category=>category.id===categoryId&&!category.archived))selectedCategory.value=categoryId
  return stageId
 }
 async function archiveCategory(category:KabanCategory,closed:boolean){
  if(!data.value||busy.value)return;const attempt=generation;busy.value=true
  try{await sharedRequest(`/api/kaban/categories/${encodeURIComponent(category.id)}/archive`,{method:'POST',body:{boardId:category.boardId||data.value.board.id,revision:category.revision,closed}});if(attempt===generation){selectedCategory.value='all';if(closed)view.value='closed';await load()}}
  catch(failure){if(attempt===generation)error.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 async function archiveTask(task:KabanTask,closed:boolean){
  if(!canComplete(task)||busy.value)return;const attempt=generation;busy.value=true
  try{await sharedRequest(`/api/kaban/tasks/${task.id}/archive`,{method:'POST',body:{boardId:task.boardId,revision:task.revision,closed}});if(attempt===generation)await load()}
  catch(failure){if(attempt===generation)error.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 const categoryActionOpen=ref(false),categoryAction=ref<'move'|'copy'>('move'),actionCategory=ref(''),categoryActionError=ref('')
 function openCategoryAction(action:'move'|'copy'){
  if(!draft.value?.id||!draft.value.canEdit)return
  const saved=data.value?.tasks.find(task=>task.id===draft.value?.id)
  if(!saved||JSON.stringify(taskBody(saved,draft.value?.scopeCategoryId))!==JSON.stringify(taskBody(draft.value))||pendingFiles.value.length){formError.value='Сначала сохраните изменения задачи.';return}
  categoryAction.value=action;actionCategory.value='';categoryActionError.value='';categoryActionOpen.value=true
 }
 async function saveCategoryAction(){
  if(!draft.value?.id||!actionCategory.value||busy.value)return
  const task=draft.value,attempt=generation;busy.value=true;categoryActionError.value=''
  try{
   const result=categoryAction.value==='copy'
    ?await sharedRequest<{id:string}>(`/api/kaban/tasks/${task.id}/copy`,{method:'POST',body:{boardId:task.boardId,revision:task.revision,categoryId:actionCategory.value}})
    :await sharedRequest<{id:string}>(`/api/kaban/tasks/${task.id}`,{method:'PUT',body:taskBody({...task,categoryIds:[actionCategory.value],scopeCategoryId:actionCategory.value,stageId:kabanCategoryStages(data.value,actionCategory.value).find(s=>!s.done)?.id||kabanCategoryStages(data.value,actionCategory.value)[0]!.id})})
   if(attempt!==generation)return
   await load();categoryActionOpen.value=false
   const next=data.value?.tasks.find(item=>item.id===result.id)
   if(next){selectedCategory.value=workspaceId.value==='all'?next.boardId+':'+actionCategory.value:actionCategory.value;view.value=next.archived?'closed':'board';await openTask(next)}
   toast.add({title:categoryAction.value==='copy'?'Создана независимая копия задачи':'Задача перемещена',color:'success'})
  }catch(failure){if(attempt===generation)categoryActionError.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 const historyCursors=ref<Record<string,string|null>>({})
 async function loadHistory(more=false){
  if(!workspaces.value.length||historyLoading.value)return
  const attempt=generation;historyLoading.value=true
  try{const boards=workspaceId.value==='all'?workspaces.value:[data.value!];const results=await Promise.all(boards.filter(board=>!more||historyCursors.value[board.board.id]).map(async board=>({boardId:board.board.id,...await sharedRequest<{events:KabanEvent[];nextBefore:string|null}>(`/api/kaban/boards/${board.board.id}/history${more?'?before='+historyCursors.value[board.board.id]:''}`)})));if(attempt===generation){if(!more)historyCursors.value={};for(const result of results)historyCursors.value[result.boardId]=result.nextBefore;history.value=[...new Map([...(more?history.value:[]),...results.flatMap(result=>result.events)].map(event=>[event.changeId||event.id,event])).values()].sort((a,b)=>BigInt(a.id)>BigInt(b.id)?-1:1);historyBefore.value=Object.values(historyCursors.value).some(Boolean)?'more':null}}
  catch(failure){if(attempt===generation)error.value=message(failure)}finally{if(attempt===generation)historyLoading.value=false}
 }
 const locationOpen=ref(false),targetVaultId=ref(''),targetWorkspace=ref<KabanWorkspace|null>(null),targetCategory=ref(''),targetStage=ref(''),locationMove=ref(false),locationError=ref(''),locationLoading=ref(false),newLocationCategory=ref('')
 const locationSources=computed(()=>(projects.data.value??[]).filter(p=>p.permission!=='viewer'&&!p.profile?.archived&&p.id!==data.value?.board.projectId).map(p=>({id:'project:'+p.id,name:p.name})))
 const targetCategoryOptions=computed(()=>targetWorkspace.value?.categories.filter(category=>!category.archived).map(category=>({label:category.name,value:category.id}))||[])
 let targetRequest=0
 watch(targetVaultId,async id=>{const ticket=++targetRequest;targetWorkspace.value=null;targetCategory.value='';targetStage.value='';newLocationCategory.value='';locationError.value='';if(!id)return;locationLoading.value=true;try{const result=await sharedRequest<KabanWorkspace>('/api/kaban?'+boardQuery(id));if(ticket!==targetRequest)return;targetWorkspace.value=result;targetCategory.value=result.categories.find(category=>!category.archived)?.id||'';targetStage.value=kabanCategoryStages(result,targetCategory.value)[0]?.id||''}catch(failure){if(ticket===targetRequest)locationError.value=message(failure)}finally{if(ticket===targetRequest)locationLoading.value=false}})
 watch(targetCategory,id=>{const stages=kabanCategoryStages(targetWorkspace.value,id);if(!stages.some(s=>s.id===targetStage.value))targetStage.value=stages.find(s=>!s.done)?.id||stages[0]?.id||''})
 function openLocation(){if(!draft.value?.id||!canOwn(draft.value))return;const saved=data.value?.tasks.find(task=>task.id===draft.value?.id);if(!saved||JSON.stringify(taskBody(saved,draft.value?.scopeCategoryId))!==JSON.stringify(taskBody(draft.value))||pendingFiles.value.length){formError.value='Сначала сохраните изменения задачи, затем откройте «Хранилища задачи».';return}locationOpen.value=true;targetVaultId.value='';targetWorkspace.value=null;locationError.value='';locationMove.value=true}
 async function saveLocation(){
  if(!draft.value||!canOwn(draft.value)||!targetWorkspace.value||busy.value||locationLoading.value)return
  const task=draft.value,target=targetWorkspace.value,attempt=generation;busy.value=true;locationError.value=''
  try{if(!targetCategory.value&&newLocationCategory.value.trim()){const category=await sharedRequest<{id:string}>('/api/kaban/categories',{method:'POST',body:{boardId:target.board.id,revision:0,data:{name:newLocationCategory.value.trim(),parentId:null,color:'#6366f1'}}});targetCategory.value=category.id}
   if(!targetCategory.value)throw Error('Выберите или создайте категорию в целевом хранилище.')
   await sharedRequest(`/api/kaban/tasks/${task.id}/location`,{method:'POST',body:{sourceBoardId:task.boardId,targetBoardId:target.board.id,revision:task.revision,stageId:targetStage.value,categoryIds:[targetCategory.value],move:locationMove.value}})
   if(attempt!==generation)return;locationOpen.value=false;editorOpen.value=false;draft.value=null;await load();toast.add({title:locationMove.value?'Задача перемещена':'Задача добавлена в хранилище',color:'success'})
  }catch(failure){if(attempt===generation)locationError.value=message(failure)}finally{if(attempt===generation)busy.value=false}
 }
 function setView(value:'board'|'closed'|'history'|'categories'){view.value=value;selectedCategory.value='all';search.value='';onlyMine.value=false;onlyOverdue.value=false;mobileOpen.value=false;if(value==='history')void loadHistory()}
 async function openLinkedTask(){
  if(embedded)return
  const id=typeof route.query.task==='string'?route.query.task:''
  const target=projectId()?`project:${projectId()}`:typeof route.query.vault==='string'?route.query.vault:'all'
  const key=`${auth.user?.id}:${target}:${id}`
  if(!id||!vault.unlocked||workspaceId.value!==target||!workspaces.value.length||openedLink===key)return
  openedLink=key
  const workspace=workspaces.value.find(item=>item.tasks.some(task=>task.id===id))
  const task=workspace?.tasks.find(item=>item.id===id)
  if(!workspace||!task){error.value='Задача удалена или у вас больше нет доступа к ней.';return}
  const categoryId=task.categoryIds.find(id=>workspace.categories.some(category=>category.id===id&&!category.archived))
  setView(task.archived?'closed':'board')
  if(categoryId)selectedCategory.value=workspaceId.value==='all'?`${workspace.board.id}:${categoryId}`:categoryId
  await openTask(task, undefined, route.query.editTask === '1' && task.canEdit && !task.archived)
 }
 if(!embedded)watch([()=>route.query.task,()=>route.query.editTask,()=>route.query.vault,()=>auth.user?.id,()=>vault.unlocked],()=>{
  openedLink=''
  if(!route.query.task||!vault.unlocked)return
  const target=projectId()?`project:${projectId()}`:typeof route.query.vault==='string'?route.query.vault:'all'
  if(workspaceId.value!==target)workspaceId.value=target
  else if(!loading.value)void load()
 },{immediate:true})
 watch([workspaceId,()=>auth.user?.id,()=>vault.unlocked],()=>{generation++;categoryActionOpen.value=false;data.value=null;workspaces.value=[];locationOpen.value=false;targetVaultId.value='';targetRequest++;loading.value=false;busy.value=false;error.value='';editorOpen.value=false;draft.value=null;editorSession++;files.value=[];filesLoading.value=false;pendingFiles.value=[];clearPreview();stagesOpen.value=false;categoryOpen.value=false;deleteOpen.value=false;view.value='board';history.value=[];historyBefore.value=null;historyLoading.value=false;mobileOpen.value=false;void load()},{immediate:true})
 if (!embedded) bindSavedFilters(() => `kaban-board:${workspaceId.value}`, reactive({selectedCategory,search,onlyMine,onlyOverdue,closedFrom,closedUntil}), () => vault.unlocked)
 watch(()=>sources.value.map(source=>source.id).join(','),()=>{void load()})
 const realtimeConnected=embedded?ref(false):useKabanRealtime(async()=>{
  const attempt=generation,id=auth.user?.id
  await shared.refresh()
  if(attempt!==generation||id!==auth.user?.id||!vault.unlocked)return
  await load(true)
  await useNotificationsStore().refresh(true)
 },()=>busy.value||loading.value)
 if(navigation){
  watch([categories,canCategorize,view,()=>data.value?.tasks],()=>{if(navigation.state.value.projectId!==projectId())return;navigation.state.value.canEdit=canCategorize.value;navigation.state.value.categories=categories.value.map(category=>({...category,count:categoryCount(category)}))},{immediate:true})
  watch(()=>navigation.state.value.createCategory,()=>{if(canCategorize.value)editCategory()})
  watch(view,value=>{if(value==='history')void loadHistory()})
  onBeforeUnmount(()=>{if(navigation.state.value.projectId===projectId())Object.assign(navigation.state.value,{projectId:'',canEdit:false,categories:[]})})
 }
 const assistantUpdated=()=>{if(!busy.value&&!editorOpen.value)void load(true)}
 if(!embedded)onMounted(()=>{window.addEventListener('assistant:updated',assistantUpdated);deadlineToday.value=todayDate();void load();timer=setInterval(()=>{deadlineToday.value=todayDate();if(!realtimeConnected.value&&!busy.value&&!editorOpen.value&&!stagesOpen.value&&document.visibilityState==='visible')void load(true)},30000)})
 onBeforeUnmount(()=>{window.removeEventListener('assistant:updated',assistantUpdated);generation++;editorSession++;clearInterval(timer);clearPreview()})
 return {project,deadlineToday,canEditStages,stageCategoryOptions,categoryBoardId,categoryBoardOptions,canCreateCategories,canAddSubcategory,createCategory,openStage,stageCategoryId,stageInherit,realtimeConnected,closedFrom,closedUntil,closedTasks,taskStamp,categoryActionOpen,categoryAction,actionCategory,categoryActionError,openCategoryAction,saveCategoryAction,taskSettings,passwordOptions,passwordEntry,totalTasks,boardStages,changeDraftVault,displayData,canComplete,canOwn,taskSourceNames,planningStages,createTaskInStage,workspaces,sourceName,locationOpen,targetVaultId,targetWorkspace,targetCategory,targetStage,locationMove,locationError,locationLoading,newLocationCategory,locationSources,targetCategoryOptions,openLocation,saveLocation,view,history,historyBefore,historyLoading,loadHistory,setView,categoryContains,categoryParent,parentOptions,archiveTask,archiveCategory,auth,vault,shared,filters,data,loading,busy,error,mobileOpen,workspaceId,workspaceName,sources,currentSource,visibleSources,categories,categoryOptions,canCategorize,structureBusy,canEdit,load,selectedCategory,search,onlyMine,onlyOverdue,tasks,planningTasks,categoryCount,chooseCategory,editorOpen,draft,formError,deleteOpen,openTask,closeEditor,chooseFiles,saveTask,rescheduleTask,moveTask,removeTask,files,filesLoading,pendingFiles,preview,previewName,clearPreview,openFile,removeFile,stagesOpen,stageDraft,stageError,editStages,addStage,shiftStage,stageCount,saveStages,peopleOptions,person,categoryOpen,categoryError,categoryForm,editCategory,saveCategory,dateLabel,todayDate,kabanOverdue}
}

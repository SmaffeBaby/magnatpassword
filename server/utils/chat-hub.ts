import type { H3Event } from 'h3'
import type { ChatTaskReference } from '../../shared/types/project-chats'
export async function resolveChatTasks(event: H3Event, context: Awaited<ReturnType<typeof requireProjectsUser>>, refs: { taskId: string; boardId: string; title?: string; projectId?: string | null; vaultId?: string | null }[], strict: boolean): Promise<ChatTaskReference[]> {
  return Promise.all(refs.map(async ref => {
    const result = await context.client.rpc('kaban_task_access', { p_actor: context.user.id, p_task: ref.taskId, p_write: false, p_board: ref.boardId })
    if (result.error) { if (strict) kabanFailure(result.error); return { ...ref, title: ref.title || 'Задача Кабана', available: false } }
    const { data: board, error } = await context.client.from('kaban_boards').select('project_id,vault_id').eq('id', ref.boardId).maybeSingle()
    if (error || !board) { if (strict) throw createError({ statusCode: 503, message: 'Не удалось открыть задачу' }); return { ...ref, title: ref.title || 'Задача Кабана', available: false } }
    return { taskId: ref.taskId, boardId: ref.boardId, title: readKabanTaskData(event, result.data).title, projectId: board.project_id, vaultId: board.vault_id, available: true, completed: !!result.data.closed_at }
  }))
}

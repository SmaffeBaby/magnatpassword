import type { KabanTaskDeadlinePreview, KabanWorkspace } from '~~/shared/types/kaban'
import type { DirectoryBoard } from '~~/shared/utils/kaban-task-directory'

interface BoardSummaries {
  directory: DirectoryBoard
  planning: KabanWorkspace
  deadlines: KabanTaskDeadlinePreview[]
}
type BoardBatch<T> = { byProject: Record<string, T>; failed: number }

type ResponseFor<S extends keyof BoardSummaries> = {
  [K in S]: BoardBatch<BoardSummaries[K]> & { summary: K }
}[S]

export function loadProjectBoards<S extends keyof BoardSummaries>(
  ids: readonly string[], summary: S, signal: AbortSignal
): Promise<ResponseFor<S>>
export async function loadProjectBoards(ids: readonly string[], summary: keyof BoardSummaries, signal: AbortSignal) {
  type T = BoardSummaries[keyof BoardSummaries]
  const byProject: Record<string, T> = {}
  let failed = 0
  // Bound URL length and avoid launching a second wave while the first is running.
  const batchSize = 40
  for (let offset = 0; offset < ids.length; offset += batchSize) {
    signal.throwIfAborted()
    const batch = ids.slice(offset, offset + batchSize)
    try {
      const result = await sharedRequest<BoardBatch<T>>(
        `/api/kaban?projects=${batch.join(',')}&summary=${summary}`, { signal }
      )
      Object.assign(byProject, result.byProject)
      failed += result.failed
    } catch (error) {
      if (signal.aborted || ids.length <= batchSize) throw error
      failed += batch.length
    }
  }
  return { byProject, failed, summary }
}

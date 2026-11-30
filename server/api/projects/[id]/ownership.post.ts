import { z } from 'zod'

const transferSchema = z.object({ userId: z.uuid(), revision: z.number().int().positive() }).strict()

export default defineEventHandler(async event => {
  const { client, user } = await requireProjectsUser(event)
  const id = projectId(event)
  const { userId, revision } = await sharedBody(event, transferSchema)
  const { error } = await client.rpc('transfer_project_ownership', {
    p_actor: user.id,
    p_id: id,
    p_revision: revision,
    p_target: userId
  })
  if (error) projectFailure(error)
  return { ok: true }
})

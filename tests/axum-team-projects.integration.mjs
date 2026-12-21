import assert from 'node:assert/strict'
import { randomBytes, randomUUID, createCipheriv, createHmac } from 'node:crypto'
import { createClient } from '@supabase/supabase-js'

const app = process.env.PROJECT_TEST_APP_URL || 'http://127.0.0.1:3003'
const database = process.env.PROJECT_TEST_API_URL || 'http://127.0.0.1:8003'
for (const address of [app, database]) {
  if (!['localhost', '127.0.0.1', '192.168.10.162'].includes(new URL(address).hostname)) {
    throw new Error('Project fixtures require local services')
  }
}
const options = { auth: { persistSession: false, autoRefreshToken: false } }
const service = createClient(database, process.env.NUXT_SUPABASE_SERVICE_ROLE_KEY, options)
const run = randomUUID()
const users = []
let checks = 0
let project, company, buyerCompany, booking, registry, owner
const timestamp = new Date().toISOString()

async function account() {
  const email = `axum-team-${users.length}-${run}@example.invalid`
  const password = randomBytes(32).toString('base64url')
  const created = await service.auth.admin.createUser({ email, password, email_confirm: true, user_metadata: { axum_test_run: run } })
  assert.ifError(created.error)
  const user = { id: created.data.user.id, email }
  users.push(user)
  const login = await createClient(database, process.env.NUXT_PUBLIC_SUPABASE_ANON_KEY, options).auth.signInWithPassword({ email, password })
  assert.ifError(login.error)
  user.token = login.data.session.access_token
  return user
}

async function req(user, path, method = 'GET', body, status = 200) {
  const multipart = body instanceof FormData
  const headers = { Authorization: `Bearer ${user.token}` }
  if (!multipart) headers['Content-Type'] = 'application/json'
  const response = await fetch(app + '/api' + path, { method, headers, body: multipart || body === undefined ? body : JSON.stringify(body) })
  if (response.status !== status) {
    const problem = await response.clone().json().catch(() => null)
    assert.equal(response.status, status, `${method} ${path}: ${problem?.message || response.statusText}`)
  }
  checks++
  return response
}
const json = async (...args) => (await req(...args)).json()
function form(fields, file, field = 'file', name = 'fixture.txt', type = 'text/plain') {
  const data = new FormData()
  for (const [key, value] of Object.entries(fields)) data.append(key, value)
  if (file) data.append(field, new Blob([file], { type }), name)
  return data
}

function sealReport(user, id, part, data) {
  const context = `shared-vault:finance-report:${user}:${id}:${part}:1`
  const key = createHmac('sha256', Buffer.from(process.env.NUXT_SHARED_VAULT_KEY, 'base64')).update(context).digest()
  const iv = randomBytes(12)
  const cipher = createCipheriv('aes-256-gcm', key, iv)
  cipher.setAAD(Buffer.from(context))
  const ciphertext = Buffer.concat([cipher.update(JSON.stringify(data)), cipher.final(), cipher.getAuthTag()])
  return { version: 1, iv: iv.toString('base64'), ciphertext: ciphertext.toString('base64') }
}

try {
  owner = await account()
  const member = await account()
  const updated = await json(owner, '/profile', 'PUT', { fullName: 'Тестовый пользователь', workEmail: 'fixture@example.com', telegram: 'https://t.me/FixtureName/' })
  assert.equal(updated.person.telegram, 'fixturename')
  assert.equal((await json(member, '/team/' + owner.id)).person.fullName, updated.person.fullName)
  const profile = await json(owner, '/profile/work-state', 'PUT', { status: 'На связи', workload: 4, mood: 8 })
  assert.deepEqual(profile.workState, { status: 'На связи', workload: 4, mood: 8 })
  assert.deepEqual((await json(owner, '/profile/work-state', 'PUT', { mood: null })).workState, { status: 'На связи', workload: 4, mood: null })
  const image = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRysAAAAASUVORK5CYII=', 'base64')
  const avatar = await json(owner, '/profile/avatar', 'POST', form({}, image, 'avatar', 'fixture.png', 'image/png'))
  assert.match(avatar.person.avatarUrl, /^\/supabase\/storage\/v1\/object\/sign\/profile-avatars\//)
  assert.equal((await json(owner, '/profile/avatar', 'DELETE')).person.avatarUrl, '')
  await json(owner, '/profile/avatar', 'POST', form({}, image, 'avatar', 'fixture.png', 'image/jpeg'), 400)

  project = (await json(owner, '/projects', 'POST', { name: `Axum input ${run}` })).id
  const inputPath = `/projects/${project}/input-data`
  const initial = await json(owner, inputPath)
  const card = { id: randomUUID(), revision: initial.revision, title: 'Входные данные', description: 'Документ', fields: [{ id: randomUUID(), label: 'Дата', type: 'date', value: '2030-01-02' }] }
  const created = await json(owner, inputPath, 'PUT', card)
  await json(owner, inputPath, 'PUT', card, 409)
  const attached = await json(owner, inputPath + '/upload', 'POST', form({ cardId: card.id, revision: String(created.revision) }, 'attachment content'))
  const file = attached.cards[0].attachments[0]
  assert.equal(await (await req(owner, inputPath + '/file?file=' + file.id)).text(), 'attachment content')
  await req(member, inputPath + '/file?file=' + file.id, 'GET', undefined, 404)
  const source = { kind: 'input', projectId: project, fileId: file.id }
  const officePath = '/office/file?source=' + encodeURIComponent(JSON.stringify(source))
  const info = await json(owner, officePath)
  assert.equal(info.canEdit, true)
  assert.equal(await (await req(owner, officePath + '&content=1&token=' + info.token)).text(), 'attachment content')
  await req(owner, officePath + '&content=1&token=stale', 'GET', undefined, 409)
  const replaced = await json(owner, '/office/file', 'PUT', form({ source: JSON.stringify(source), token: info.token }, 'updated attachment'))
  assert.notEqual(replaced.source.fileId, file.id)
  assert.equal(await (await req(owner, inputPath + '/file?file=' + replaced.source.fileId)).text(), 'updated attachment')
  const currentInputs = await json(owner, inputPath)
  const editResponse = await json(owner, '/assistant/edit', 'POST', { kind: 'project', targetId: `${project}/input/${card.id}`, field: 'title', value: 'Входные данные обновлены', revision: currentInputs.revision })
  assert.match(editResponse.message, /сохранено/)
  const editedInputs = await json(owner, inputPath)
  assert.equal(editedInputs.cards[0].title, 'Входные данные обновлены')
  await json(owner, '/assistant/upload', 'POST', form({ projectId: project, targetId: `input:${card.id}`, revision: String(editedInputs.revision) }, 'assistant attachment', 'file', 'assistant.txt'))
  const uploadedInputs = await json(owner, inputPath)
  const assistantFile = uploadedInputs.cards[0].attachments.find(f => f.name === 'assistant.txt')
  assert.ok(assistantFile)
  const afterAssistant = await json(owner, inputPath, 'DELETE', { revision: uploadedInputs.revision, id: card.id, attachmentId: assistantFile.id })
  const removed = await json(owner, inputPath, 'DELETE', { revision: afterAssistant.revision, id: card.id, attachmentId: replaced.source.fileId })
  assert.equal(removed.cards[0].attachments.length, 0)
  assert.equal((await json(owner, inputPath, 'DELETE', { revision: removed.revision, id: card.id })).cards.length, 0)

  const spaces = `/projects/${project}/spaces`
  const space = randomUUID(), note = randomUUID(), document = randomUUID(), stroke = randomUUID()
  await json(owner, spaces, 'POST', { space, id: space, action: 'create', data: { name: 'Тест доски' } })
  assert.ok((await json(owner, '/spaces')).find(row => row.id === project).spaces.some(row => row.id === space))
  const asset = (await json(owner, spaces + '/' + space + '/files', 'POST', form({}, 'space attachment', 'file', 'fixture.csv', 'text/csv'))).id
  assert.equal(await (await req(owner, spaces + '/' + space + '/files/' + asset)).text(), 'space attachment')
  assert.ok((await json(owner, spaces + '/' + space + '/files')).some(row => row.id === asset))
  const preview = await json(owner, spaces + '/thumbnail?space=' + space + '&file=' + asset + '&asset=true')
  assert.equal(preview.kind, 'cells')
  assert.equal(preview.rows[0][0], 'space attachment')
  await req(member, spaces + '/' + space + '/files/' + asset, 'GET', undefined, 403)
  await json(owner, spaces, 'POST', { space, id: note, action: 'put', data: { kind: 'note', x: 10, y: 20, text: 'Текст' } })
  await json(owner, spaces, 'POST', { space, id: document, action: 'put', data: { kind: 'document', x: 50, y: 20, assetId: asset } })
  await json(owner, spaces, 'POST', { space, id: stroke, action: 'put', data: { kind: 'stroke', x: 50, y: 20, points: [[0, 0], [1, 1]] } })
  await json(owner, spaces + '/erase?space=' + space, 'POST', { ids: [stroke, note] })
  const objectList = async id => (await json(owner, spaces + '?space=' + id)).objects
  const objects = await objectList(space)
  assert.equal(objects.length, 2)
  await json(owner, spaces + '/layers?space=' + space, 'POST', { changes: [{ id: note, revision: objects.find(o => o.id === note).revision, x: 90 }] })
  assert.equal((await objectList(space)).find(o => o.id === note).data.x, 90)
  const copy = await json(owner, spaces + '/group?space=' + space, 'POST', { mode: 'paste', target: space, ids: [note] })
  assert.equal(copy.ids.length, 1)
  assert.equal((await objectList(space)).find(o => o.id === copy.ids[0]).data.x, 120)
  const archived = await req(owner, spaces + '/export?space=' + space)
  assert.equal(archived.headers.get('content-type'), 'application/zip')
  const restored = await json(owner, spaces + '/import', 'POST', form({}, await archived.arrayBuffer(), 'file', 'space.zip', 'application/zip'))
  const restoredObjects = await objectList(restored.id)
  assert.equal(restoredObjects.length, 3)
  const restoredAsset = restoredObjects.find(o => o.data.kind === 'document').data.assetId
  assert.notEqual(restoredAsset, asset)
  assert.equal(await (await req(owner, spaces + '/' + restored.id + '/files/' + restoredAsset)).text(), 'space attachment')
  assert.deepEqual(await json(owner, spaces + '/resources?space=' + space), {})
  assert.ok(Array.isArray(await json(owner, spaces + '/subscriptions?space=' + space)))

  const companyData = { company: `Компания ${run}`, inn: '', kpp: '', ogrn: '1234567890123', director: '', address: '', bankAccount: '', isOwnLegalEntity: false }
  company = (await json(owner, '/projects/companies', 'POST', companyData)).id
  const companyRow = (await json(owner, '/projects/companies')).find(row => row.id === company)
  assert.equal(companyRow.ogrn, companyData.ogrn)
  await json(owner, '/projects/companies', 'POST', companyData, 409)
  const { ogrn, ...rest } = companyData
  await json(owner, '/projects/companies/' + company, 'PUT', { ...rest, revision: companyRow.revision, director: 'Руководитель' })
  const changed = (await json(owner, '/projects/companies')).find(row => row.id === company)
  assert.equal(changed.ogrn, ogrn)
  await json(member, '/projects/companies/' + company, 'PUT', { ...companyData, revision: changed.revision }, 404)
  buyerCompany = (await json(owner, '/projects/companies', 'POST', { ...companyData, company: `Покупатель ${run}` })).id
  const estimateUrl = `/projects/${project}/estimate`
  const companiesUrl = `/projects/${project}/companies`
  const estimate = await json(owner, estimateUrl)
  const linked = await json(owner, companiesUrl, 'PUT', { catalogId: company, revision: estimate.revision })
  const both = await json(owner, companiesUrl, 'PUT', { catalogId: buyerCompany, revision: linked.revision })
  const sellerId = both.counterparties.find(row => row.catalogId === company).id
  const buyerId = both.counterparties.find(row => row.catalogId === buyerCompany).id
  const item = { id: randomUUID(), kind: 'product', name: 'Позиция', image: '', link: '', quantity: 2, price: 600, currency: 'RUB', deadline: '', counterpartyId: sellerId, vatRate: 20, fields: [] }
  const saved = await json(owner, estimateUrl, 'PUT', { revision: both.revision, items: [item], details: { revenueMode: 'manual', revenueAmount: 2400, revenueVatRate: 20 } })
  const financialSummary = (await json(owner, '/projects/summaries')).find(row => row.projectId === project)
  assert.equal(financialSummary.financials.cost, 1200)
  assert.equal(financialSummary.financials.revenue, 2400)
  assert.equal(financialSummary.financials.profit, 1000)
  await json(owner, companiesUrl, 'DELETE', { catalogId: company, revision: saved.revision }, 409)
  const contractInput = { code: '1', number: `Проект ${run}`, sellerId, buyerId, date: '2030-01-02', deadline: '2030-01-30', source: 'expenses', itemIds: [item.id] }
  const contractsUrl = `/projects/${project}/contracts`
  const contract = await json(owner, contractsUrl, 'POST', { estimateRevision: saved.revision, contract: contractInput })
  const contractList = await json(owner, contractsUrl)
  const contractRow = contractList.contracts.find(row => row.id === contract.id)
  assert.equal(contractRow.amount, 1200)
  assert.equal(contractRow.vatAmount, 200)
  await json(owner, estimateUrl, 'PUT', { revision: contractList.estimateRevision, items: [] }, 400)
  const projectFiles = contractsUrl + '/' + contract.id + '/files'
  const projectFile = await json(owner, projectFiles, 'POST', form({ kind: 'supplement' }, 'project contract file'))
  assert.ok((await json(owner, projectFiles)).some(row => row.id === projectFile.id))
  assert.equal(await (await req(owner, projectFiles + '/' + projectFile.id)).text(), 'project contract file')
  const registryProject = await json(owner, '/contract-register/project/' + contract.id)
  assert.equal(registryProject.contract.amount, 1200)
  assert.ok(registryProject.files.some(row => row.id === projectFile.id))
  assert.equal(await (await req(owner, '/contract-register/project/' + contract.id + '/files/' + projectFile.id)).text(), 'project contract file')
  await json(owner, projectFiles + '/' + projectFile.id, 'DELETE')
  const executionUrl = `/projects/${project}/execution`
  const execution = await json(owner, executionUrl)
  assert.equal(execution.contracts[0].id, contract.id)
  await json(owner, executionUrl, 'PUT', { revision: execution.revision, estimateRevision: execution.estimateRevision, state: execution.state })
  assert.deepEqual((await json(owner, executionUrl)).state, execution.state)
  const closing = await json(owner, `/projects/${project}/closing`)
  assert.deepEqual(closing.execution.state, execution.state)
  assert.equal(closing.execution.contracts[0].amount, 1200)
  const closePath = `/projects/${project}/closing`
  const defaultDoc = prefix => ({ number: prefix + contractInput.code, date: contractInput.deadline, title: null, body: null })
  const kit = { contractId: contract.id, act: defaultDoc('АП-'), upd: { enabled: true, document: defaultDoc('УПД-') }, confirmations: { contractSigned: true, appendicesSigned: false, advancePaid: false, fulfilled: false, actSigned: false, updSigned: false }, deadlines: {} }
  const closingWrite = { revision: closing.revision, estimateRevision: closing.estimateRevision, executionRevision: closing.executionRevision, state: { ...closing.state, kits: [kit] } }
  if (process.env.LEGACY_TEST_APP_URL) {
    const response = await fetch(process.env.LEGACY_TEST_APP_URL + '/api' + closePath, { method: 'PUT', headers: { Authorization: `Bearer ${owner.token}`, 'Content-Type': 'application/json' }, body: JSON.stringify(closingWrite) })
    assert.equal(response.status, 200, await response.text())
  } else await json(owner, closePath, 'PUT', closingWrite)
  const confirmed = await json(owner, closePath)
  assert.equal(confirmed.state.kits[0].confirmations.contractSigned, true)
  assert.equal(confirmed.audit[contract.id].contractSigned.by, owner.id)
  const progress = await json(owner, `/projects/${project}/progress`)
  assert.equal(progress.contracts[0].done, 1)
  const processMap = await json(owner, `/projects/${project}/process-map`)
  assert.equal(processMap.contracts[0].documents.length, 3)
  assert.equal(processMap.contracts[0].checks.find(c => c.key === 'contractSigned').confirmed, true)
  for (const [path, body] of [
    [`/projects/${project}/estimate-export`, { format: 'xlsx', view: { hiddenRows: [], hiddenColumns: [] } }],
    [`/projects/${project}/contracts/export`, { format: 'xlsx' }],
    ['/projects/companies/export', { format: 'xlsx', isOwnLegalEntity: false }],
    [`/projects/${project}/execution/export`, { format: 'docx', kind: 'contract', contractId: contract.id }],
    [`/projects/${project}/closing/export`, { format: 'docx', kind: 'act', contractId: contract.id }]
  ]) {
    const exported = await req(owner, path, 'POST', body)
    assert.equal(Buffer.from(await exported.arrayBuffer()).subarray(0, 4).toString('hex'), '504b0304')
  }
  if (process.env.TEST_PDF_RENDERING === '1') {
    for (const [path, body] of [
      [`/projects/${project}/estimate-export`, { format: 'pdf', view: { hiddenRows: [], hiddenColumns: [] } }],
      [`/projects/${project}/closing/export`, { format: 'pdf', kind: 'act', contractId: contract.id }]
    ]) {
      const pdf = await req(owner, path, 'POST', body)
      assert.equal(Buffer.from(await pdf.arrayBuffer()).subarray(0, 5).toString(), '%PDF-')
    }
  }
  const context = await json(owner, `/assistant/context?projectId=${project}`)
  assert.equal(context.project.id, project)
  const targets = await json(owner, `/assistant/edit-targets?kind=project&projectId=${project}`)
  assert.ok(targets.targets.some(target => target.id === `${project}/details`))
  const answer = await json(owner, '/assistant/chat', 'POST', { messages: [{ role: 'user', content: 'Посчитай 12 * 8' }] })
  assert.match(answer.message, /96/)
  const streamed = await req(owner, '/assistant/chat', 'POST', { stream: true, messages: [{ role: 'user', content: 'Спасибо' }] })
  assert.match(await streamed.text(), /"type":"reply"/)
  if (process.env.TEST_ASSISTANT_MODEL === '1') {
    const modelAnswer = await json(owner, '/assistant/chat', 'POST', { messages: [{ role: 'user', content: 'Привет! Расскажи, как пользоваться главной страницей.' }] })
    assert.ok(typeof modelAnswer.message === 'string' && modelAnswer.message.length > 10)
  }
  assert.ok(Array.isArray((await json(owner, '/notifications')).notifications))
  const board = await json(owner, `/kaban?project=${project}`)
  const category = await json(owner, '/kaban/categories', 'POST', { boardId: board.board.id, revision: 0, data: { name: 'Категория помощника', color: '#222255', parentId: null } })
  const taskBody = { boardId: board.board.id, stageId: board.board.stages.find(stage => !stage.done).id, categoryIds: [category.id], participantIds: [], revision: 0, data: { title: 'Задача помощника', description: 'Проверка', dueOn: '2031-02-01', todos: [] } }
  const task = await json(owner, '/assistant/action', 'POST', { ...taskBody, operation: 'create_task' })
  const storedTask = (await json(owner, `/kaban?project=${project}`)).tasks.find(t => t.id === task.id)
  assert.equal(storedTask.title, taskBody.data.title)
  await json(owner, `/kaban/tasks/${task.id}`, 'DELETE', { boardId: board.board.id, revision: storedTask.revision })
  const changedContract = await json(owner, contractsUrl + '/' + contract.id, 'PUT', { estimateRevision: (await json(owner, estimateUrl)).revision, revision: contractRow.revision, contract: { ...contractInput, code: '2' } })
  const staleClosing = await json(owner, closePath)
  assert.ok(staleClosing.needsReview.includes(contract.id))
  await json(owner, closePath, 'PUT', { revision: staleClosing.revision, estimateRevision: staleClosing.estimateRevision, executionRevision: staleClosing.executionRevision, state: { ...staleClosing.state, kits: [] } })
  await json(owner, contractsUrl + '/' + contract.id, 'DELETE', { revision: changedContract.revision, estimateRevision: (await json(owner, estimateUrl)).revision })
  const cleared = await json(owner, estimateUrl, 'PUT', { revision: (await json(owner, estimateUrl)).revision, items: [] })
  const unlinked = await json(owner, companiesUrl, 'DELETE', { catalogId: company, revision: cleared.revision })
  await json(owner, companiesUrl, 'DELETE', { catalogId: buyerCompany, revision: unlinked.revision })
  const buyerRow = (await json(owner, '/projects/companies')).find(row => row.id === buyerCompany)
  await json(owner, '/projects/companies/' + buyerCompany, 'DELETE', { revision: buyerRow.revision })
  buyerCompany = undefined

  const standalone = { code: 'Р', number: `Реестр ${run}`, seller: 'Исполнитель', buyer: 'Покупатель', date: '2030-01-02', deadline: '2030-01-30', amount: 1200, vatAmount: 200, notes: '', fields: [] }
  const createdRegistry = await json(owner, '/contract-register', 'POST', standalone)
  registry = createdRegistry.id
  const registryUrl = '/contract-register/standalone/' + registry
  const updatedRegistry = await json(owner, registryUrl, 'PUT', { ...standalone, revision: createdRegistry.revision, notes: 'Редакция' })
  assert.equal((await json(owner, registryUrl)).contract.notes, 'Редакция')
  const registryExport = await req(owner, registryUrl + '/export', 'POST', { format: 'xlsx' })
  assert.equal(Buffer.from(await registryExport.arrayBuffer()).subarray(0, 4).toString('hex'), '504b0304')
  assert.ok((await json(member, '/contract-register?q=' + run)).contracts.some(row => row.id === registry))
  assert.ok((await json(owner, '/contract-register/calendar?month=2030-01&q=' + run)).contracts.some(row => row.id === registry))
  const registryFileId = randomUUID()
  const registryFile = await json(owner, registryUrl + '/files', 'POST', form({ fileId: registryFileId, kind: 'contract' }, 'registry file'))
  assert.equal(registryFile.revision, updatedRegistry.revision + 1)
  assert.equal((await json(owner, registryUrl + '/files', 'POST', form({ fileId: registryFileId, kind: 'contract' }, 'registry file'))).revision, registryFile.revision)
  assert.equal(await (await req(member, registryUrl + '/files/' + registryFileId)).text(), 'registry file')
  await json(member, registryUrl + '/files/' + registryFileId, 'DELETE', undefined, 403)
  const removedRegistryFile = await json(owner, registryUrl + '/files/' + registryFileId, 'DELETE')
  await json(owner, registryUrl, 'DELETE', { revision: removedRegistryFile.revision })
  registry = undefined

  await json(owner, '/projects/companies/' + company, 'DELETE', { revision: changed.revision })
  company = undefined

  const input = { stage: 'execution', kind: 'contract', name: `Шаблон ${run}`, description: 'Тест', template: { title: 'Договор № {{number}}', body: 'Стороны: {{seller}} и {{buyer}}' } }
  await json(owner, '/projects/document-templates', 'POST', { ...input, template: { title: '{{positions}}', body: 'Текст' } }, 400)
  const template = (await json(owner, '/projects/document-templates', 'POST', input)).id
  const previous = await json(owner, '/projects/document-templates/' + template)
  assert.deepEqual(previous.template, input.template)
  const matches = await json(member, '/projects/document-templates?stage=execution&q=' + run)
  assert.ok(matches.items.some(row => row.id === template && !row.canEdit))
  await json(member, '/projects/document-templates/' + template, 'PUT', { ...input, revision: previous.revision }, 403)
  await json(owner, '/projects/document-templates/' + template, 'PUT', { ...input, revision: previous.revision, description: 'Обновлено' })
  assert.equal((await json(owner, '/projects/document-templates/' + template)).description, 'Обновлено')

  const date = new Date(Date.UTC(2080, 0, 1 + randomBytes(2).readUInt16BE() % 360)).toISOString().slice(0, 10)
  const meeting = { date, start: '11:00', end: '12:00', title: `Бронь ${run}`, notes: '', participantIds: [member.id] }
  booking = (await json(owner, '/meeting-room', 'POST', form({ booking: JSON.stringify(meeting) }, 'meeting file'), 201)).id
  const bookingRow = await json(member, '/meeting-room/' + booking)
  assert.equal(bookingRow.canEdit, false)
  assert.equal(bookingRow.participants[0].id, member.id)
  assert.ok((await json(owner, '/meeting-room?from=' + date + '&to=' + date)).some(row => row.id === booking))
  assert.equal(await (await req(member, '/meeting-room/' + booking + '/file')).text(), 'meeting file')
  await json(member, '/meeting-room', 'POST', form({ booking: JSON.stringify(meeting) }), 409)
  await json(member, '/meeting-room/' + booking, 'DELETE', undefined, 404)
  await json(owner, '/meeting-room/' + booking, 'PUT', form({ booking: JSON.stringify({ ...meeting, revision: bookingRow.revision, removeAttachment: true }) }))
  await req(owner, '/meeting-room/' + booking + '/file', 'GET', undefined, 404)
  await json(owner, '/meeting-room/' + booking, 'PUT', form({ booking: JSON.stringify({ ...meeting, revision: bookingRow.revision }) }), 409)
  await json(owner, '/meeting-room/' + booking, 'DELETE')
  booking = undefined

  const personal = await json(owner, '/personal-vault')
  const credential = { id: randomUUID(), title: 'Тест переноса', url: '', username: 'test', password: 'fixture-only', notes: '', categoryId: '', favorite: false, createdAt: timestamp, updatedAt: timestamp }
  const subscriptionId = randomUUID()
  const subscription = { price: 250, currency: 'RUB', periodCount: 1, periodUnit: 'month', startsOn: '2030-01-01', paidUntil: '2030-02-01', autoRenew: true }
  credential.customFields = [{ id: subscriptionId, label: 'Подписка', type: 'subscription', value: '', subscription }]
  const payment = { id: randomUUID(), entryId: credential.id, fieldId: subscriptionId, service: credential.title, label: 'Подписка', amount: 250, currency: 'RUB', paidAt: timestamp, periodFrom: '2030-01-01', periodUntil: '2030-02-01' }
  await json(owner, '/personal-vault', 'PUT', { revision: personal.revision, data: { ...personal.data, entries: [credential], subscriptionPayments: [payment] } })
  assert.equal((await json(owner, '/finance-subscriptions/migrate', 'POST')).migrated, 1)
  assert.equal((await json(owner, '/finance-subscriptions/migrate', 'POST')).migrated, 0)
  const migratedCard = (await json(owner, '/shared-cards')).find(card => card.entry.kind === 'subscription')
  assert.equal(migratedCard.entry.financeSubscription.subscription.primaryCard.entryId, credential.id)
  assert.equal(migratedCard.payments[0].entryId, migratedCard.entry.id)
  assert.equal((await json(owner, '/relationship-cards/migrate', 'POST')).migrated, 1)
  assert.equal((await json(owner, '/relationship-cards/migrate', 'POST')).migrated, 0)
  const relationship = (await json(owner, '/shared-cards')).find(card => card.entry.kind === 'relationship')
  assert.ok(relationship.entry.links.some(link => link.targetEntryId === migratedCard.entry.id))
  assert.equal(relationship.entry.password, '')
  assert.equal((await json(owner, '/personal-vault')).data.entries[0].password, credential.password)
  const credentials = await json(owner, '/assistant/edit-targets?kind=credential')
  const credentialTarget = credentials.targets.find(t => t.id === `personal/${credential.id}`)
  assert.equal(credentialTarget.fields.find(f => f.id === 'password').value, '')
  await json(owner, '/assistant/edit', 'POST', { kind: 'credential', targetId: credentialTarget.id, field: 'notes', value: 'Правка помощника', revision: credentialTarget.revision })
  assert.equal((await json(owner, '/personal-vault')).data.entries[0].notes, 'Правка помощника')

  const report = randomUUID()
  const pdf = Buffer.from('%PDF-1.7\nSynthetic fixture\n%%EOF\n')
  const summary = { id: report, title: 'Тест отчёта', from: '2030-01-01', to: '2030-12-31', createdAt: timestamp, currency: 'all', search: '', vaultNames: [], totals: [], paymentCount: 0, serviceCount: 0, filename: 'fixture.pdf' }
  const inserted = await service.from('finance_reports').insert({ id: report, user_id: owner.id, created_at: timestamp, encrypted_summary: sealReport(owner.id, report, 'summary', summary), encrypted_pdf: sealReport(owner.id, report, 'pdf', { pdf: pdf.toString('base64') }) })
  assert.ifError(inserted.error)
  const reports = await json(owner, '/finance-reports')
  assert.equal(reports.total, 1)
  assert.deepEqual(reports.items[0], summary)
  assert.deepEqual(Buffer.from(await (await req(owner, '/finance-reports/' + report)).arrayBuffer()), pdf)
  await req(member, '/finance-reports/' + report, 'GET', undefined, 404)
  await json(member, '/finance-reports/' + report, 'DELETE', undefined, 404)
  await json(owner, '/finance-reports/' + report, 'DELETE')
  assert.equal((await json(owner, '/finance-reports')).total, 0)
  if (process.env.TEST_PDF_RENDERING === '1') {
    const report = await json(owner, '/finance-reports', 'POST', { title: 'Отчёт миграции', from: '2020-01-01', to: '2029-12-31', vaultIds: ['personal'], currency: 'all', search: '' })
    assert.equal(report.paymentCount, 1)
    assert.equal(Buffer.from(await (await req(owner, '/finance-reports/' + report.id)).arrayBuffer()).subarray(0, 5).toString(), '%PDF-')
    await json(owner, '/finance-reports/' + report.id, 'DELETE')
  }
  console.log(`Team, project inputs, catalogs, meeting and reports: ${checks} HTTP checks passed.`)
} finally {
  if (booking) assert.ifError((await service.from('meeting_room_bookings').delete().eq('id', booking).eq('creator_id', owner.id)).error)
  if (registry) { await service.from('registry_contract_files').delete().eq('contract_id', registry); await service.from('registry_contracts').delete().eq('id', registry).eq('owner_id', owner.id) }
  if (project) assert.ifError((await service.from('projects').delete().eq('id', project).eq('owner_id', owner.id)).error)
  if (buyerCompany) assert.ifError((await service.from('project_companies').delete().eq('id', buyerCompany).eq('owner_id', owner.id)).error)
  if (company) assert.ifError((await service.from('project_companies').delete().eq('id', company).eq('owner_id', owner.id)).error)
  for (const user of users.reverse()) {
    const lookup = await service.auth.admin.getUserById(user.id)
    assert.ifError(lookup.error)
    assert.equal(lookup.data.user.user_metadata.axum_test_run, run)
    assert.ifError((await service.auth.admin.deleteUser(user.id)).error)
  }
}

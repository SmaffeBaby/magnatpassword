import assert from 'node:assert/strict'
import { randomBytes, randomUUID } from 'node:crypto'
import { createClient } from '@supabase/supabase-js'

const app = process.env.PROJECT_TEST_APP_URL || 'http://127.0.0.1:3003'
const database = process.env.PROJECT_TEST_API_URL || 'http://127.0.0.1:8003'
for (const address of [app, database]) {
  if (!['localhost', '127.0.0.1', '192.168.10.162'].includes(new URL(address).hostname)) {
    throw new Error('Vault and document fixtures require local services')
  }
}

const options = { auth: { persistSession: false, autoRefreshToken: false } }
const service = createClient(database, process.env.NUXT_SUPABASE_SERVICE_ROLE_KEY, options)
const run = randomUUID()
const users = []
let fixtureProject
let checks = 0

async function account() {
  const email = `axum-vault-${users.length}-${run}@example.invalid`
  const password = randomBytes(32).toString('base64url')
  const created = await service.auth.admin.createUser({ email, password, email_confirm: true, user_metadata: { axum_test_run: run } })
  assert.ifError(created.error)
  const user = { id: created.data.user.id, email }
  users.push(user)
  const client = createClient(database, process.env.NUXT_PUBLIC_SUPABASE_ANON_KEY, options)
  const login = await client.auth.signInWithPassword({ email, password })
  assert.ifError(login.error)
  user.token = login.data.session.access_token
  return user
}

async function request(user, path, method = 'GET', data, status = 200) {
  const multipart = data instanceof FormData
  const headers = { Authorization: `Bearer ${user.token}` }
  if (!multipart) headers['Content-Type'] = 'application/json'
  const body = multipart || data === undefined ? data : JSON.stringify(data)
  const response = await fetch(app + '/api' + path, { method, headers, body })
  if (response.status !== status) {
    const problem = await response.clone().json().catch(() => null)
    assert.equal(response.status, status, `${method} ${path}: ${problem?.message || response.statusText}`)
  }
  checks++
  return response
}

async function json(...args) {
  return (await request(...args)).json()
}

function entry(category, title) {
  const timestamp = new Date().toISOString()
  return { id: randomUUID(), title, url: '', username: 'test only', password: 'synthetic secret', notes: '',
    categoryId: category, favorite: false, createdAt: timestamp, updatedAt: timestamp }
}

try {
  const owner = await account()
  const member = await account()
  const outsider = await account()
  const { id: vault } = await json(owner, '/shared-vaults', 'POST', { name: `Rust fixture ${run}` })
  const shared = async user => (await json(user, '/shared-vaults')).find(value => value.id === vault)
  const directory = await shared(owner)
  const visible = entry('allowed', 'Allowed fixture')
  const hidden = entry('hidden', 'Hidden fixture')
  await json(owner, `/shared-vaults/${vault}`, 'PUT', {
    revision: directory.revision,
    data: { version: 1, entries: [visible, hidden], categories: [
      { id: 'allowed', name: 'Allowed', icon: 'i-lucide-key', color: '#112233' },
      { id: 'hidden', name: 'Hidden', icon: 'i-lucide-lock', color: '#223344' },
    ] },
  })
  await json(owner, `/shared-vaults/${vault}/members`, 'POST', {
    revision: (await shared(owner)).revision, email: member.email, categoryIds: ['allowed'],
  })
  const restricted = await shared(member)
  assert.deepEqual(restricted.data.entries.map(row => row.id), [visible.id])
  assert.equal(restricted.canManageStructure, false)
  const attempted = structuredClone(restricted.data)
  attempted.entries[0].categoryId = 'hidden'
  await json(member, `/shared-vaults/${vault}`, 'PUT', { revision: restricted.revision, data: attempted }, 403)
  const edit = structuredClone(restricted.data)
  edit.entries[0].title = 'Changed allowed fixture'
  await json(member, `/shared-vaults/${vault}`, 'PUT', { revision: restricted.revision, data: edit })
  assert.deepEqual((await shared(owner)).data.entries.find(row => row.id === hidden.id), hidden)
  const card = await json(member, '/shared-cards', 'POST', {
    entry: edit.entries[0], vaultIds: [vault], origin: { vaultId: vault, revision: (await shared(member)).revision },
  })
  assert.equal((await json(outsider, '/shared-cards')).some(row => row.id === card.id), false)
  assert.equal((await json(member, '/workspace')).cards.find(row => row.id === card.id).entry.title, edit.entries[0].title)
  const part = await json(owner, '/projects', 'POST', { name: `Rust documents and chat ${run}` })
  fixtureProject = { id: part.id, owner: owner.id }
  const project = `/projects/${part.id}`
  const choices = await json(owner, project + '/passwords/choices')
  const choice = choices.find(row => row.source.sourceId === card.id)
  assert.ok(choice)
  assert.equal(Object.hasOwn(choice, 'password'), false)
  const copied = await json(owner, project + '/passwords', 'POST', { source: choice.source })
  assert.equal((await json(owner, project + '/passwords')).find(row => row.id === copied.id).entry.password, visible.password)
  await json(outsider, project + '/passwords', 'GET', undefined, 404)
  const folder = await json(owner, project + '/documents/folders', 'POST', { action: 'create', name: 'Тестовая папка' })
  const upload = new FormData()
  upload.append('file', new Blob(['fixture contents'], { type: 'text/plain' }), 'Проверка.txt')
  upload.append('folderId', folder.id)
  const doc = await json(owner, project + '/documents', 'POST', upload)
  const list = await json(owner, project + '/documents')
  assert.equal(list.find(item => item.id === doc.id).folderId, folder.id)
  const contents = await request(owner, project + `/documents/${doc.id}/content?revision=1`)
  assert.equal(await contents.text(), 'fixture contents')
  await json(outsider, project + `/documents/${doc.id}/content`, 'GET', undefined, 404)
  const blank = await request(owner, '/office/blank?kind=pdfcraft')
  const template = await json(owner, project + '/documents/create', 'POST', { kind: 'pdfcraft', name: 'Шаблон', folderId: null })
  const created = await request(owner, project + '/documents/' + template.id + '/content')
  assert.deepEqual(Buffer.from(await created.arrayBuffer()), Buffer.from(await blank.arrayBuffer()))
  const archive = await request(owner, project + '/documents/export', 'POST', { folderId: folder.id })
  assert.equal(archive.headers.get('content-type'), 'application/zip')
  const archiveBytes = await archive.arrayBuffer()
  const archiveFolder = await json(owner, project + '/documents/folders', 'POST', { action: 'create', name: 'Архив' })
  const archiveForm = new FormData()
  archiveForm.append('file', new Blob([archiveBytes]), 'fixture.zip')
  archiveForm.append('folderId', archiveFolder.id)
  assert.deepEqual(await json(owner, project + '/documents/import', 'POST', archiveForm), { files: 1, folders: 0 })
  const imported = (await json(owner, project + '/documents')).find(item => item.folderId === archiveFolder.id)
  assert.equal(imported.name, 'Проверка.txt')
  assert.equal(await (await request(owner, project + '/documents/' + imported.id + '/content')).text(), 'fixture contents')
  const storedForm = new FormData()
  storedForm.append('file', new Blob([archiveBytes]), 'fixture.zip')
  const storedArchive = await json(owner, project + '/documents', 'POST', storedForm)
  assert.deepEqual(await json(owner, project + '/documents/' + storedArchive.id + '/extract', 'POST', { folderId: null, revision: 1 }), { files: 1, folders: 0 })
  const chat = await json(owner, project + '/chats', 'POST', { name: 'Fixture chat', members: [] })
  const messages = project + `/chats/${chat.id}/messages`
  const chatUpload = new FormData()
  chatUpload.append('file', new Blob(['forwarded bytes']), 'file.txt')
  const chatFile = await json(owner, project + '/chats/' + chat.id + '/files', 'POST', chatUpload)
  const fromProject = await json(owner, project + '/chats/' + chat.id + '/files/from-project', 'POST', { fileId: doc.id, revision: 1 })
  const message = { id: randomUUID(), text: 'Тестовое сообщение', fileIds: [chatFile.id, fromProject.id], passwordIds: [copied.id] }
  await json(owner, messages, 'POST', message)
  const page = await json(owner, messages)
  assert.equal(page.messages.find(row => row.id === message.id).text, message.text)
  await json(owner, messages + '/' + message.id, 'PUT', { revision: 1, text: 'Исправлено' })
  assert.equal((await json(owner, messages + '?search=исправлено')).messages.find(row => row.id === message.id).text, 'Исправлено')
  const materials = await json(owner, project + '/chats/' + chat.id + '/materials?tab=files&q=Проверка')
  assert.equal(materials.items[0].file.name, 'Проверка.txt')
  const target = await json(owner, project + '/chats', 'POST', { name: 'Forward target', members: [] })
  const forward = { operationId: randomUUID(), source: { projectId: part.id, chatId: chat.id, messageIds: [message.id] }, target: { projectId: part.id, chatId: target.id } }
  const sent = await json(owner, '/chats/forward', 'POST', forward)
  assert.deepEqual(await json(owner, '/chats/forward', 'POST', forward), sent)
  const targetUrl = project + '/chats/' + target.id
  const forwarded = (await json(owner, targetUrl + '/messages')).messages.find(row => row.id === sent.ids[0])
  assert.equal(forwarded.text, 'Исправлено')
  assert.equal(forwarded.forwardedFrom.authorId, owner.id)
  assert.equal(forwarded.passwordCopies[0].password, visible.password)
  assert.equal(await (await request(owner, targetUrl + '/files/' + forwarded.files.find(file => file.name === 'file.txt').id)).text(), 'forwarded bytes')
  const board = await json(owner, `/kaban?project=${part.id}`)
  const category = await json(owner, '/kaban/categories', 'POST', {
    boardId: board.board.id, revision: 0, data: { name: 'Rust задачи', color: '#222255', parentId: null },
  })
  const taskBody = {
    boardId: board.board.id, stageId: board.board.stages.find(stage => !stage.done).id,
    categoryIds: [category.id], participantIds: [], revision: 0,
    data: { title: 'Тест задачи', description: 'Проверка', dueOn: '2031-02-01', todos: [] },
  }
  const task = await json(owner, '/kaban/tasks', 'POST', taskBody)
  const loaded = await json(owner, `/kaban?project=${part.id}`)
  const stored = loaded.tasks.find(row => row.id === task.id)
  assert.equal(stored.title, taskBody.data.title)
  assert.equal(stored.blocks[0].value, taskBody.data.description)
  const taskForm = new FormData()
  taskForm.append('file', new Blob(['task attachment']), 'task.txt')
  const taskFile = await json(owner, '/kaban/tasks/' + task.id + '/files', 'POST', taskForm)
  const copyTask = await json(owner, '/kaban/tasks/' + task.id + '/copy', 'POST', {
    boardId: board.board.id, revision: stored.revision, categoryId: category.id,
  })
  const copyFiles = await json(owner, '/kaban/tasks/' + copyTask.id + '/files')
  assert.equal(copyFiles.length, 1)
  assert.notEqual(copyFiles[0].id, taskFile.id)
  assert.equal(await (await request(owner, '/kaban/tasks/' + copyTask.id + '/files/' + copyFiles[0].id)).text(), 'task attachment')
  await json(owner, '/kaban/tasks/' + task.id + '/files/' + taskFile.id, 'DELETE')
  await json(outsider, `/kaban?project=${part.id}`, 'GET', undefined, 403)
  await json(owner, `/kaban/tasks/${task.id}/archive`, 'POST', {
    boardId: board.board.id, revision: stored.revision, closed: true,
  })
  assert.equal((await json(owner, `/kaban?project=${part.id}`)).tasks.find(row => row.id === task.id).archived, true)
  const historyUrl = '/kaban/boards/' + board.board.id + '/history'
  const history = await json(owner, historyUrl)
  assert.ok(history.events.some(event => event.label === 'Создана задача: Тест задачи'))
  assert.ok(history.events.some(event => event.label === 'Задача закрыта: Тест задачи'))
  assert.ok(history.events.every(event => /^[a-f0-9]{64}$/.test(event.changeId)))
  await json(owner, historyUrl + '?before=0', 'GET', undefined, 400)
  await json(owner, '/team/' + owner.id + '/activity')
  const retention = await json(owner, historyUrl + '-settings')
  const removed = await json(owner, historyUrl, 'DELETE', { revision: retention.revision, throughId: history.events[0].id })
  assert.equal(removed.removed, history.events.length)
  await json(owner, project + `/documents/${doc.id}`, 'DELETE', { revision: 1 })
  console.log(`Vault, document, task and chat integration: ${checks} HTTP checks passed.`)
} finally {
  if (fixtureProject) {
    const deleted = await service.from('projects').delete()
      .eq('id', fixtureProject.id).eq('owner_id', fixtureProject.owner)
    assert.ifError(deleted.error)
  }
  for (const user of users.reverse()) {
    const lookup = await service.auth.admin.getUserById(user.id)
    assert.ifError(lookup.error)
    assert.equal(lookup.data.user.user_metadata.axum_test_run, run)
    const { data } = await service.auth.admin.getUserById(user.id)
    if (data.user?.user_metadata?.axum_test_run !== run) throw new Error('Fixture ownership could not be verified')
    const deleted = await service.auth.admin.deleteUser(user.id)
    assert.ifError(deleted.error)
  }
}

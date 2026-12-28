import { defineStore } from 'pinia'

type Picture = { image: Blob; blur: number }
type Background = { pictures: Picture[]; selected: number; homeOnly: boolean }

const initial = (): Background => ({ pictures: [], selected: -1, homeOnly: false })

// Keep personal images on the device, separate from the synced card layout.
async function storage(user: string, value?: Background): Promise<Background | undefined> {
  const db = await new Promise<IDBDatabase>((resolve, reject) => {
    const request = indexedDB.open('workspace-backgrounds', 1)
    request.onupgradeneeded = () => request.result.createObjectStore('accounts')
    request.onsuccess = () => resolve(request.result)
    request.onerror = () => reject(request.error)
  })
  try {
    return await new Promise<Background | undefined>((resolve, reject) => {
      const transaction = db.transaction('accounts', value ? 'readwrite' : 'readonly')
      const store = transaction.objectStore('accounts')
      const read = value ? undefined : store.get(user)
      if (value) store.put(value, user)
      transaction.oncomplete = () => resolve(read?.result)
      transaction.onabort = () => reject(transaction.error)
    })
  } finally { db.close() }
}

export const useWorkspaceBackgroundStore = defineStore('workspace-background', () => {
  const auth = useAuthStore(), vault = useVaultStore()
  const owner = computed(() => vault.unlocked && auth.user?.id)
  const saved = shallowRef(initial())
  const draft = shallowRef(saved.value)
  const current = computed(() => draft.value.pictures[draft.value.selected])
  const loading = ref(false)
  const error = ref('')
  const changed = computed(() => draft.value !== saved.value)
  const limit = 6

  watch(owner, async (id, _, onCleanup) => {
    let expired = false
    onCleanup(() => { expired = true })
    saved.value = draft.value = initial()
    loading.value = false
    error.value = ''
    if (!import.meta.client || !id) return
    loading.value = true
    try {
      const value = await storage(id)
      if (!expired && value) saved.value = draft.value = value
    } catch {
      if (!expired) error.value = 'Не удалось открыть галерею. Проверьте доступ к хранилищу браузера.'
    } finally { if (!expired) loading.value = false }
  }, { immediate: true, flush: 'sync' })

  function select(index: number) {
    draft.value = { ...draft.value, selected: index }
  }

  function add(image: Blob) {
    if (draft.value.pictures.length >= limit) return
    const pictures = [...draft.value.pictures, { image, blur: 0 }]
    draft.value = { ...draft.value, pictures, selected: pictures.length - 1 }
  }

  function remove() {
    const { selected, pictures } = draft.value
    const remaining = pictures.filter((_, index) => index !== selected)
    draft.value = remaining.length ? { ...draft.value, selected: -1, pictures: remaining } : initial()
  }

  function blur(amount: number) {
    const pictures = draft.value.pictures.map((item, index) =>
      index === draft.value.selected ? { ...item, blur: amount } : item)
    draft.value = { ...draft.value, pictures }
  }

  function setHomeOnly(homeOnly: boolean) {
    draft.value = { ...draft.value, homeOnly }
  }

  async function save() {
    const id = owner.value, value = draft.value
    if (!id || !changed.value) return
    try {
      await storage(id, value)
      if (id === owner.value) saved.value = value
    } catch {
      throw new Error('Не удалось сохранить фон. Проверьте свободное место в браузере.')
    }
  }

  function cancel() { draft.value = saved.value }
  return { draft, current, loading, error, changed, limit, select, add, remove, blur, setHomeOnly, cancel, save }
})

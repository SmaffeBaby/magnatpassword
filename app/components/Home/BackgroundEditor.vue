<script setup lang="ts">
import BackgroundImage from '~/components/Layout/BackgroundImage.vue'

const wallpaper = useWorkspaceBackgroundStore()
const home = useHomeLayoutStore()
const picker = ref<HTMLInputElement>()
const busy = defineModel<boolean>('busy', { required: true })
const error = ref('')
onBeforeUnmount(() => { busy.value = false })
const selected = computed(() => wallpaper.current)
const canAdd = computed(() => wallpaper.draft.pictures.length < wallpaper.limit)

async function prepare(file: File) {
  if (!['image/jpeg', 'image/png', 'image/webp'].includes(file.type) || file.size > 12 * 1024 * 1024) {
    throw new Error('Выберите JPG, PNG или WebP размером до 12 МБ.')
  }
  const image = new Image()
  image.src = URL.createObjectURL(file)
  try {
    await image.decode()
    const scale = Math.min(1, 2560 / Math.max(image.naturalWidth, image.naturalHeight))
    const canvas = document.createElement('canvas')
    canvas.width = Math.max(1, Math.round(image.naturalWidth * scale))
    canvas.height = Math.max(1, Math.round(image.naturalHeight * scale))
    const context = canvas.getContext('2d')
    if (!context) throw new Error('Не удалось подготовить фон.')
    context.drawImage(image, 0, 0, canvas.width, canvas.height)
    return await new Promise<Blob>((resolve, reject) => canvas.toBlob(
      data => data ? resolve(data) : reject(new Error('Не удалось подготовить фон.')), 'image/webp', .87
    ))
  } finally { URL.revokeObjectURL(image.src) }
}

async function upload(event: Event) {
  const input = event.target as HTMLInputElement
  const files = Array.from(input.files ?? [])
  input.value = ''
  if (!files.length || busy.value || home.saving) return
  error.value = ''
  if (files.length + wallpaper.draft.pictures.length > wallpaper.limit) {
    error.value = 'В галерее помещается до шести изображений. Удалите лишние или выберите меньше файлов.'
    return
  }
  busy.value = true
  const original = wallpaper.draft
  try {
    const images: Blob[] = []
    for (const file of files) {
      if (!home.editing || wallpaper.draft !== original) return
      images.push(await prepare(file))
    }
    if (home.editing && wallpaper.draft === original) images.forEach(wallpaper.add)
  } catch (failure) {
    error.value = failure instanceof Error && !(failure instanceof DOMException)
      ? failure.message : 'Не удалось прочитать изображение. Выберите другой файл.'
  } finally { busy.value = false }
}
</script>

<template>
  <fieldset class="wallpaper-settings" :disabled="busy || home.saving || wallpaper.loading || !!wallpaper.error">
    <legend>Фон страницы</legend>
    <p>Изображения сохраняются для вашего аккаунта в этом браузере.</p>
    <div class="wallpaper-gallery">
      <button type="button" class="wallpaper-choice default-background" :aria-pressed="!selected" @click="wallpaper.select(-1)">
        <UIcon name="i-lucide-ban" /> Без фона
      </button>
      <button v-for="(picture, index) in wallpaper.draft.pictures" :key="index" type="button"
        class="wallpaper-choice" :aria-label="`Фон ${index + 1}`" :aria-pressed="wallpaper.draft.selected === index"
        @click="wallpaper.select(index)">
        <BackgroundImage :image="picture.image" />
        <UIcon v-if="wallpaper.draft.selected === index" name="i-lucide-circle-check" class="chosen" />
      </button>
      <button v-if="canAdd" type="button" class="wallpaper-choice upload" @click="picker?.click()">
        <UIcon :name="busy ? 'i-lucide-loader-circle' : 'i-lucide-image-plus'" />
        {{ busy ? 'Загрузка…' : 'Загрузить' }}
      </button>
      <input ref="picker" hidden multiple type="file" accept="image/png,image/jpeg,image/webp" aria-label="Загрузить фон" @change="upload" />
    </div>
    <p v-if="canAdd">JPG, PNG или WebP до 12 МБ. В галерее до шести изображений.</p>
    <div v-if="selected" class="wallpaper-controls">
      <div class="preview">
        <BackgroundImage :image="selected.image" :blur="selected.blur" />
      </div>
      <div class="options">
        <label for="wallpaper-blur">Размытие <output for="wallpaper-blur">{{ selected.blur }} px</output></label>
        <input id="wallpaper-blur" type="range" min="0" max="40" :value="selected.blur"
          @input="wallpaper.blur(Number(($event.target as HTMLInputElement).value))" />
        <label class="scope">
          <input type="checkbox" :checked="wallpaper.draft.homeOnly"
            @change="wallpaper.setHomeOnly(($event.target as HTMLInputElement).checked)" />
          Только на главной
        </label>
        <UButton variant="ghost" color="error" icon="i-lucide-trash-2" label="Удалить изображение" size="sm" @click="wallpaper.remove" />
      </div>
    </div>
    <UAlert v-if="error || wallpaper.error" color="error" :description="error || wallpaper.error" />
  </fieldset>
</template>

<style scoped>
.wallpaper-settings { min-width: 0; display: grid; gap: 12px; color: #334155; font-size: 14px; }
legend { font-size: 17px; font-weight: 600; margin-bottom: 4px; }
p { font-size: 13px; color: #64748b; }
.wallpaper-gallery { display: grid; grid-template-columns: repeat(auto-fill, minmax(100px, 1fr)); gap: 10px; }
.wallpaper-choice, .preview {
  position: relative;
  overflow: hidden;
  border-radius: 12px;
  background: #f8fafc;
  border: 1px solid #e2e8f0;
}
.wallpaper-choice {
  height: 82px;
  display: grid;
  place-content: center;
  justify-items: center;
  gap: 6px;
  font-size: 13px;
  cursor: pointer;
}
.wallpaper-choice .iconify { width: 21px; height: 21px; }
.wallpaper-choice:hover, .wallpaper-choice[aria-pressed=true] { border-color: var(--ui-primary); }
.wallpaper-choice[aria-pressed=true] { outline: 2px solid var(--ui-primary); outline-offset: 1px; }
.chosen { position: absolute; right: 6px; top: 6px; background: white; border-radius: 50%; color: var(--ui-primary); }
.upload { border-style: dashed; color: var(--ui-primary); }
.wallpaper-controls { display: grid; grid-template-columns: 1fr 1fr; gap: 22px; align-items: center; }
.preview { height: 155px; }
.options { display: grid; gap: 12px; justify-items: start; }
.options label { display: flex; width: 100%; align-items: center; gap: 8px; }
output { margin-left: auto; font-variant-numeric: tabular-nums; }
input { accent-color: var(--ui-primary); cursor: pointer; }
input[type=range] { width: 100%; }
@media (max-width: 600px) {
  .wallpaper-controls { grid-template-columns: 1fr; gap: 14px; }
  .wallpaper-gallery { grid-template-columns: repeat(3, 1fr); }
}
</style>

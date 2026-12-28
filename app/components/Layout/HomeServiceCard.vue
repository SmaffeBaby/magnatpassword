<script setup lang="ts">
import ServiceShortcutCards from './ServiceShortcutCards.vue'
import type { HomeAppId } from '~~/shared/types/home-layout'
import { homeApps } from '~~/shared/utils/home-layout'

const props = defineProps<{ service: HomeAppId; span: number }>()
const route = useRoute()
const open = ref(false)
const app = computed(() => homeApps[props.service])
const boxedIcon = computed(() => ['spaces', 'projects', 'contracts'].includes(props.service))
const titleId = useId()
const illustration = computed(() => {
  if (props.service === 'passwords') return 'i-lucide-shield-check'
  if (props.service === 'spaces') return 'i-lucide-layers'
  return app.value.icon
})

const descriptions: Record<HomeAppId, string> = {
  passwords: 'Все пароли, избранное и категории',
  finances: 'Подписки и история списаний',
  relationships: 'Карта связей между записями',
  projects: 'Проекты, контрагенты и шаблоны',
  spaces: 'Рабочие пространства проектов',
  team: 'Участники команды и ваш профиль',
  kaban: 'Личные и командные задачи',
  contracts: 'Договоры и календарь сроков',
  'meeting-room': 'Расписание встреч и календарь',
  applications: 'Редакторы документов, таблиц и PDF'
}

watch(() => route.fullPath, () => { open.value = false })
</script>

<template>
  <UPopover
    v-model:open="open"
    :content="{ side: 'bottom', align: 'center', sideOffset: 14, collisionPadding: 16 }"
    :ui="{ content: 'home-service-popover z-[80] rounded-2xl p-5 bg-white shadow-xl' }"
  >
    <button type="button" class="password-glass password-launch-card"
      :class="{ 'is-tall': span > 1 }"
      :style="{ '--card-span': span }"
      :aria-label="app.label"
    >
      <img v-if="service === 'passwords'" src="/password.svg" alt="" width="44" height="44" />
      <span v-else-if="boxedIcon" class="projects-app-icon projects-launch-icon">
        <UIcon :name="app.icon" />
      </span>
      <UIcon v-else-if="service === 'applications'" :name="app.icon" class="size-11 shrink-0" />
      <UIcon v-else :name="app.icon" class="finance-app-icon" />
      <span v-if="span > 1" class="bento-art" aria-hidden="true">
        <UIcon :name="illustration" />
      </span>
      <span class="bento-title">{{ app.label }}</span>
      <span class="bento-description">{{ descriptions[service] }}</span>
      <span class="bento-action" aria-hidden="true">Открыть <UIcon name="i-lucide-arrow-right" /></span>
    </button>

    <template #content>
      <section class="home-service-menu" :aria-labelledby="titleId">
        <h2 :id="titleId">{{ app.label }}</h2>
        <ServiceShortcutCards v-if="open" :service="service" @choose="open = false"/>
      </section>
    </template>
  </UPopover>
</template>

<style scoped>
.bento-description, .bento-action, .bento-art {
  display: none;
}

@media (min-width: 1024px) {
  .password-launch-card {
    --inset: clamp(20px, 1.8vw, 28px);
    grid-row: span var(--card-span);
    width: 100%;
    min-width: 0;
    overflow: hidden;
    flex-direction: column;
    align-items: flex-start;
    justify-content: flex-end;
    gap: 5px;
    text-align: left;
    padding: 24px var(--inset) 22px;
    border: 1px solid #e5e8ed;
    border-radius: 18px;
    background: white;
    box-shadow: 0 2px 4px #17203306, 0 10px 24px #17203308;
    color: #303342;
    font-size: clamp(20px, 1.55vw, 24px);
    line-height: 1.18;
    letter-spacing: -.035em;
    cursor: pointer;
    backdrop-filter: none;
  }

  .password-launch-card > :is(img, .iconify, .projects-launch-icon) {
    --size: 38px;
    width: var(--size);
    height: var(--size);
    padding: 0;
    flex: none;
    color: #334155;
    margin-bottom: 6px;
    transform-origin: left bottom;
  }

  .password-launch-card > .projects-launch-icon { background: none; }
  .projects-launch-icon > .iconify { width: 100%; height: 100%; }
  .bento-title { font-weight: 650; }
  .bento-description {
    display: block;
    font-size: 15px;
    font-weight: 400;
    line-height: 1.4;
    letter-spacing: -.012em;
    color: #697386;
  }

  .bento-action {
    display: flex;
    align-items: center;
    gap: 7px;
    position: absolute;
    left: var(--inset);
    bottom: 12px;
    font-size: 14px;
    font-weight: 600;
    letter-spacing: 0;
    color: #46507d;
    opacity: 0;
    transform: translateY(100%);
  }

  .is-tall {
    padding-bottom: var(--inset);
    background: radial-gradient(ellipse at 70% 0%, #eff2fc, transparent 70%), white;
  }

  .is-tall .bento-art {
    display: grid;
    place-items: center;
    position: absolute;
    inset: 0 0 140px;
    z-index: -1;
    overflow: hidden;
    mask-image: linear-gradient(black 68%, transparent);
    background: radial-gradient(#8e97b747 1px, transparent 1px) center / 14px 14px;
  }

  .bento-art::before {
    content: '';
    position: absolute;
    width: 132px;
    height: 132px;
    border-radius: 50%;
    background: linear-gradient(145deg, #fff, #e0e5f6);
    border: 1px solid white;
    box-shadow: 0 10px 30px #333b7521, 0 0 0 24px #ffffff57, 0 0 0 48px #ffffff50;
  }

  .bento-art .iconify {
    position: relative;
    width: 72px;
    height: 72px;
    color: #58608d;
  }

  .password-launch-card:is(:hover, :focus-visible, [aria-expanded="true"]) {
    border-color: #cdd1df;
    box-shadow: 0 8px 26px #252a4412;
    transform: none;
  }
  .password-launch-card:is(:hover, :focus-visible, [aria-expanded="true"]) > :is(img, .iconify, .projects-launch-icon) {
    transform: translateY(-24px) scale(.8);
  }
  .password-launch-card:is(:hover, :focus-visible, [aria-expanded="true"]) > :is(.bento-title, .bento-description) {
    transform: translateY(-24px);
  }
  .password-launch-card:is(:hover, :focus-visible, [aria-expanded="true"]) .bento-art {
    transform: translateY(-12px);
  }
  .password-launch-card:is(:hover, :focus-visible, [aria-expanded="true"]) .bento-action {
    opacity: 1;
    transform: none;
  }

  @media (prefers-reduced-motion: no-preference) {
    .password-launch-card > span, .password-launch-card > img {
      transition: transform .3s ease, opacity .3s ease;
    }
  }
}


:global(.home-service-popover) {
  max-height: var(--reka-popover-content-available-height, calc(100vh - 32px));
  overflow-y: auto;
}

.home-service-menu {
  width: min(560px, calc(100vw - 72px));
}

.home-service-menu h2 {
  margin-bottom: 16px;
  color: #334155;
  font-size: 18px;
  font-weight: 600;
}

</style>

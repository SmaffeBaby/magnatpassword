import { setCustomIconsLoader } from '@iconify/vue'

export default defineNuxtPlugin({
  dependsOn: ['@nuxt/icon'],
  setup() {
    if (!useRuntimeConfig().public.staticWeb) return
    // Nuxt bundles literal icon names. Stored category icons can use any Lucide name.
    setCustomIconsLoader(async names => {
      const { default: catalog } = await import('@iconify-json/lucide/icons.json')
      const icons = Object.fromEntries(names.flatMap(name => {
        if (!Object.hasOwn(catalog.icons, name)) return []
        return [[name, catalog.icons[name as keyof typeof catalog.icons]]]
      }))
      return { prefix: 'lucide', width: catalog.width, height: catalog.height, icons }
    }, 'lucide')
  }
})

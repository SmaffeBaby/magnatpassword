import { createClient } from '@supabase/supabase-js'
export default defineNuxtPlugin(async () => {
  const config = useRuntimeConfig()
  // The static web image receives only the public key at container startup.
  const publicConfig = config.public.staticWeb
    ? await $fetch<{ supabaseUrl: string; supabaseAnonKey: string }>('/runtime-config.json', { cache: 'no-store' })
    : config.public
  const supabase = createClient(new URL(backendUrl(publicConfig.supabaseUrl), window.location.origin).href, publicConfig.supabaseAnonKey, {
    // Keep realtime JSON framing compatible with native and web clients.
    realtime: { vsn: '1.0.0' }
  })
  return { provide: { supabase } }
})

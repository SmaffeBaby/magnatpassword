#!/bin/sh
set -eu
: "${NUXT_PUBLIC_SUPABASE_ANON_KEY:?Set the public Supabase anonymous key}"
export MAGNAT_WEB_BUILD_ID="$(cat /etc/magnat/web-build-id)"
export MAGNAT_SCRIPT_HASHES="$(cat /etc/magnat/script-hashes)"
# JSON encoding avoids injecting environment values into executable JavaScript.
jq -n --arg key "$NUXT_PUBLIC_SUPABASE_ANON_KEY" --arg url "${NUXT_PUBLIC_SUPABASE_URL:-/supabase}" \
  '{supabaseUrl: $url, supabaseAnonKey: $key}' > /srv/runtime-config.json.tmp
mv /srv/runtime-config.json.tmp /srv/runtime-config.json
exec caddy run --config /etc/caddy/Caddyfile --adapter caddyfile

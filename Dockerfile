FROM node:24-alpine AS document-editors
WORKDIR /editors
RUN apk add --no-cache unzip
COPY scripts/prepare-document-editors.mjs scripts/document-editors.json ./scripts/
RUN --mount=type=cache,target=/editors/artifacts/document-editors node scripts/prepare-document-editors.mjs

FROM node:24-alpine AS dependencies
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci

FROM dependencies AS build
COPY nuxt.config.ts tsconfig.json content.config.ts ./
COPY app ./app
COPY server ./server
COPY shared ./shared
COPY modules ./modules
COPY i18n ./i18n
COPY public ./public
COPY scripts/prepare-static-web.mjs ./scripts/prepare-static-web.mjs
COPY --from=document-editors /editors/public/editors ./public/editors
RUN export MAGNAT_WEB_BUILD_ID="$(node scripts/prepare-static-web.mjs .output/public id)" && \
    MAGNAT_STATIC_WEB=1 NODE_OPTIONS=--max-old-space-size=1536 npm run generate && \
    node scripts/prepare-static-web.mjs .output/public

# Optional development target for hot reload on a developer machine.
FROM dependencies AS development
WORKDIR /app
COPY --from=document-editors /editors/public/editors /opt/magnat/editors
RUN chown node:node /app
USER node
EXPOSE 3000
HEALTHCHECK --interval=10s --timeout=8s --start-period=90s CMD node -e "fetch('http://127.0.0.1:3000/api/health').then(r => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))"
CMD ["npm", "run", "dev:local", "--", "--host", "0.0.0.0", "--port", "3000"]

# Production serves only static files and proxies requests, with no Node runtime.
FROM caddy:2-alpine AS runner
RUN apk add --no-cache jq curl
COPY --from=build /app/.output/public /srv
COPY --from=build /app/.output/web-build-id /app/.output/script-hashes /etc/magnat/
COPY deploy/web/Caddyfile /etc/caddy/Caddyfile
COPY deploy/web/entrypoint.sh /usr/local/bin/magnat-web
EXPOSE 3000 3001
HEALTHCHECK --interval=10s --timeout=8s --start-period=10s CMD curl --fail --silent --max-time 5 http://127.0.0.1:3000/api/health >/dev/null
ENTRYPOINT ["/bin/sh", "/usr/local/bin/magnat-web"]

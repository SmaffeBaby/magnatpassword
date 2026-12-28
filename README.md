# MagnatPassword

## Локальная разработка

Откройте [https://localhost:3003](https://localhost:3003). Docker публикует сайт
на 127.0.0.1. HTTP на этом же порту перенаправляет на HTTPS.

В `.env` укажите следующие значения. При хранении моделей на внешнем SSD добавьте
`:docker-compose.ssd.yml` в конец `COMPOSE_FILE` и задайте `OLLAMA_DATA_DIR`.

```dotenv
COMPOSE_FILE=docker-compose.yml:docker-compose.dev.yml
MAGNAT_SERVER_URL=https://localhost:3003
```

В `supabase/.env` задайте `SITE_URL=https://localhost:3003`,
`API_EXTERNAL_URL=https://localhost:3003/supabase/auth/v1` и
`SUPABASE_PUBLIC_URL=http://localhost:8003`.

```sh
npm run docker:dev
docker compose logs -f app backend
```

Команда `npm run docker:up` запускает тот же режим в фоне. Остановка — `npm run docker:down`.
При первом запуске Cargo компилирует зависимости. Nuxt обновляет интерфейс через
Vite HMR. При изменениях в `backend/src`, `Cargo.toml` или `Cargo.lock` Cargo
компилирует отладочный бинарник в томе Docker. Пока сборка идёт или содержит
ошибки, запросы обслуживает предыдущая версия. После успешной сборки перезапускается
только процесс Rust. После изменения зависимостей npm пересоберите образ
командой `docker compose up -d --build app`.

Если браузер ещё не доверяет локальному центру сертификации Caddy, скопируйте
публичный сертификат и добавьте его в доверенные на этом Mac.

```sh
mkdir -p .local
docker compose cp proxy:/data/caddy/pki/authorities/local/root.crt .local/localhost-root.crt
```

Для интеграционных тестов и импорта сметы через Node.js выполните в этом терминале
`export NODE_EXTRA_CA_CERTS=.local/localhost-root.crt`.

## Сервер на Rust

Docker Compose запускает `backend` (Axum и Tokio) и `redis` во внутренней
сети. Веб- и нативные клиенты продолжают использовать текущие адреса
`/api/…`. В dev-режиме Nuxt передаёт эти запросы в Axum и проксирует
`/supabase/…`, включая Realtime WebSocket, в API-шлюз Supabase. Rust обращается к существующим Supabase Auth
и PostgREST, а файлы релизов читает с существующего тома. Redis хранит
лимиты запросов, кэш истории обновлений и подписанные ссылки на аватары.
Rust проверяет сессию при каждом защищённом запросе.

При локальном запуске Nuxt вне Docker запустите Rust с переменными
`NUXT_SUPABASE_URL`, `NUXT_SUPABASE_SERVICE_ROLE_KEY`,
`NUXT_RELEASES_DIRECTORY`, `NUXT_RELEASES_BUILD_TOKEN` и
`NUXT_SHARED_VAULT_KEY` из конфигурации
проекта. По умолчанию Rust слушает `127.0.0.1:3100`, а Redis ожидается на
`redis://127.0.0.1:6379`. Адрес Redis задаётся через `MAGNAT_REDIS_URL`.

Перед первым автоматическим развёртыванием статического фронтенда и Rust-метрик обновите
установленный на сервере `/usr/local/sbin/magnat-deploy` из доверенной
ревизии `deploy/github/deploy.py`. Обновлённый приёмник собирает веб-образ и оба Rust-образа
до применения конфигурации Compose.

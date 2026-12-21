# MagnatPassword

## Статический веб-фронтенд (Caddy)

Рабочий стек запускает `app` на Caddy. Node.js применяется при сборке Nuxt,
публичные файлы копируются в итоговый образ, а ключ публичного доступа Supabase
передаётся контейнеру при запуске. Приватные серверные ключи находятся у `backend`.

Для локального HTTPS используйте те же Compose-файлы, что и ранее, без
`docker-compose.dev.yml`. Например, с внешним SSD:

```dotenv
COMPOSE_FILE=docker-compose.yml:docker-compose.override.yml:docker-compose.ssd.yml
```

```sh
docker compose up -d --build --wait backend metrics app proxy
```

Откройте [локальный сайт](https://192.168.10.162:3003/). После изменений во
фронтенде пересоберите `app`. Сервис `metrics` собирает метрики Docker и Linux на
Rust и атомарно обновляет `/metrics/snapshot.json`.

Для разработки с автообновлением можно отдельно подключить локальный профиль
`docker-compose.dev.yml` в конец `COMPOSE_FILE`, затем пересобрать `app` и
пересоздать `proxy`. Этот режим запускает Nuxt development server и не применяется
на рабочем сервере. Чтобы вернуться к статическому режиму, уберите профиль и
пересоберите `app`, затем пересоздайте `proxy`.

## Сервер на Rust

Docker Compose запускает `backend` (Axum и Tokio) и `redis` во внутренней
сети. Веб- и нативные клиенты продолжают использовать текущие адреса
`/api/…`. Caddy отправляет эти запросы в Axum и проксирует
`/supabase/…`, включая Realtime WebSocket, в API-шлюз Supabase. Rust обращается к существующим Supabase Auth
и PostgREST, а файлы релизов читает с существующего тома. Redis хранит
лимиты запросов, кэш истории обновлений и подписанные ссылки на аватары.
Rust проверяет сессию при каждом защищённом запросе.

После изменения файлов в `backend/` пересоберите сервис `backend`.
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

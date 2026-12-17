# MagnatPassword

## Автообновление фронтенда в Docker Desktop

Добавьте `:docker-compose.dev.yml` в конец существующей строки `COMPOSE_FILE`
в локальном `.env`. Сохраните файлы, которые уже подключают локальный HTTPS
и внешний SSD. Например:

```dotenv
COMPOSE_FILE=docker-compose.yml:docker-compose.override.yml:docker-compose.ssd.yml:docker-compose.dev.yml
```

Следующая команда применит настройку к запущенному стеку и запустит Rust-бэкенд.

```sh
docker compose up -d --build --wait backend app
```

При первом запуске всего стека используйте `docker compose up -d --build --wait`.

Откройте [локальный сайт](https://192.168.10.162:3003/) и сохраняйте изменения
в `app/`. Nuxt обновляет компоненты и стили в открытой вкладке.
Файлы из `server/`, `shared/`, `i18n/` и `public/` поступают из рабочей копии.
Команда сборки снова нужна при изменении npm-зависимостей, Dockerfile
или версии встроенных редакторов.
После удаления серверного модуля пересоздайте `app`, чтобы Nuxt
пересобрал список автоимпортов.

## Сервер на Rust

Docker Compose запускает `backend` (Axum и Tokio) и `redis` во внутренней
сети. Веб- и нативные клиенты продолжают использовать текущие адреса
`/api/…`. Nuxt передаёт перенесённые запросы на адрес из
`NUXT_RUST_BACKEND_URL`. Rust обращается к существующим Supabase Auth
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

Перед первым автоматическим развёртыванием версии с Rust обновите
установленный на сервере `/usr/local/sbin/magnat-deploy` из доверенной
ревизии `deploy/github/deploy.py`. Обновлённый приёмник собирает оба образа
до применения конфигурации Compose.

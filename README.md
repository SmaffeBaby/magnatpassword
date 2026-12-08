# MagnatPassword

## Автообновление фронтенда в Docker Desktop

Добавьте `:docker-compose.dev.yml` в конец существующей строки `COMPOSE_FILE`
в локальном `.env`. Сохраните файлы, которые уже подключают локальный HTTPS
и внешний SSD. Например:

```dotenv
COMPOSE_FILE=docker-compose.yml:docker-compose.override.yml:docker-compose.ssd.yml:docker-compose.dev.yml
```

Для запущенного стека примените настройку к сервису `app`:

```sh
docker compose up -d --build --wait --no-deps app
```

При первом запуске всего стека используйте `docker compose up -d --build --wait`.

Откройте [локальный сайт](https://192.168.10.162:3003/) и сохраняйте изменения
в `app/`. Nuxt обновляет компоненты и стили в открытой вкладке.
Файлы из `server/`, `shared/`, `i18n/` и `public/` поступают из рабочей копии.
Команда сборки снова нужна при изменении npm-зависимостей, Dockerfile
или версии встроенных редакторов.

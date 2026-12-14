# Разработка

Все команды выполняются из корня репозитория.

## Встречи и расшифровки

На новом стенде доступны звонки и локальные записи. Для общей истории нужен
`KIOTALK_COORDINATOR_URL` с тем же адресом, что у клиентов. Для соединений
между компьютерами нужен HTTPS. Только на том же компьютере допустим
`http://127.0.0.1:8080`. Подписанные события LiveKit поступают на
`/api/v1/events/livekit`. Ключи в файлах разработки предназначены для стенда.

Все шесть переменных по умолчанию равны `0`. Для включения задайте `1`.
После изменения окружения пересоздайте только службу ссылок командой
`docker compose -f docker/compose.yaml up -d --no-deps link`.

| Переменная | Что включает | Что ещё требуется |
|---|---|---|
| `KIOTALK_HISTORY_READ` | Привязка устройства и чтение своих встреч | Адрес координатора |
| `KIOTALK_RECORDING_REGISTRATION` | Регистрация встреч, проверка состава и приём событий | История |
| `KIOTALK_RECOGNITION_CLAIMS` | Подготовка входа, назначения и публикация | История |
| `KIOTALK_DIRECT_TRANSFER` | Передача между участниками, в том числе разрешённых оригиналов | Назначения |
| `KIOTALK_TEAM_WORKERS` | Обработка на доверенных компьютерах | Прямая передача, назначение и согласие |
| `KIOTALK_LOCAL_INTEGRATIONS` | Локальные подключения агентов | История и разрешение владельца |

Отключение регистрации и отключение назначений действуют независимо.
Для остановки обработки оставьте историю включённой и задайте
`KIOTALK_RECOGNITION_CLAIMS=0`. Чтобы не добавлять новые встречи в историю,
отключите также регистрацию. Данные в SQLite сохраняются.

Перед обновлением подготовьте закрытый каталог для копий. В контейнере
служба работает от UID 10001. Команда для тестового стенда с новым именем файла

    docker compose -f docker/compose.yaml exec link kiotalk-admin backup --db /data/link/kiotalk.db --output /data/link/before-v5.db --json

Для базы v3 или v4 до обновления используйте **новую** утилиту на узле с доступом к
исходной базе. Команда `backup` работает без запущенной службы и без миграции.
Храните проверенный снимок отдельно от рабочего диска с теми же ограничениями
доступа. [Проверка восстановления и порядок возврата](../docs/superpowers/summaries/2026-12-14-transcription-rollout.md).

## Локальный сервер

Запуск сервера:

    docker compose -f docker/compose.yaml up -d livekit

Остановка:

    docker compose -f docker/compose.yaml down

Журналы:

    docker compose -f docker/compose.yaml logs --tail 50 livekit

Ключи разработки: `devkey` и `devsecret`.

База серверов — SQLite в каталоге `docker/data/link`. Каталог нужен до первого старта, и он должен принадлежать пользователю контейнера (`kiotalk`, uid 10001), иначе сервис не создаст файл:

    mkdir -p docker/data/link && sudo chown 10001:10001 docker/data/link

Запуск вместе со сервисом учётных записей:

    docker compose -f docker/compose.yaml up -d --build

Заводка администратора (локальная команда CLI у базы — базу создаёт сама команда):

    docker compose -f docker/compose.yaml run --rm --entrypoint kiotalk-admin link \
      create-admin --db /data/link/kiotalk.db --login admin

Дальше — CLI по API (пароль администратора спросит скрытым вводом; для скриптов —
`--admin-password` или переменная `KIOTALK_ADMIN_PASSWORD`):

    docker compose -f docker/compose.yaml exec link kiotalk-admin create-account \
      --url http://127.0.0.1:8080 --login admin --username anna --name Анна --password <пароль>
    docker compose -f docker/compose.yaml exec link kiotalk-admin create-server \
      --url http://127.0.0.1:8080 --login admin --name Штаб
    docker compose -f docker/compose.yaml exec link kiotalk-admin add-member \
      --url http://127.0.0.1:8080 --login admin --server <id сервера> --username anna

Списки — `list-accounts`, `list-servers`, `list-members --server <id>`; смена пароля
учётки — `set-password`; у всех команд есть `--json` для машинного вывода.

Переменные сервиса: `KIOTALK_LISTEN`, `KIOTALK_LIVEKIT_URL`, `KIOTALK_LIVEKIT_API`,
`KIOTALK_LIVEKIT_KEY`, `KIOTALK_LIVEKIT_SECRET`, `KIOTALK_DB` (путь к файлу базы),
`KIOTALK_TOKEN_TTL_SECS` (по умолчанию 21600).

При старте LiveKit пишет в журнал `secret is too short` для `devkey`: сервер требует секрет от 32 символов. Для разработки это сообщение ожидаемо, токены по этим ключам работают.

Настройки клиента лежат в `%APPDATA%\kiotalk\config.toml`: адрес сервиса
(`service_url`), токен сессии (`session_token`), флаги микрофона и шумоподавления,
порядок серверов (`servers`). Адрес и токен появляются после первого входа: на
экране «Вход» вводят адрес сервиса, логин и пароль учётной записи; для разработки
это `http://127.0.0.1:8080`, учётку заводит CLI (выше) или веб-консоль
`http://127.0.0.1:8080/admin`.

Запись встречи по умолчанию лежит в `Документы\Kiotalk\<дата время> <имя сервера>`: файл в WAV на каждого участника и `manifest.json`. Другую папку выбирают в диалоге кнопкой «Запись».

Журнал клиента:

    $env:RUST_LOG = "kiotalk=debug,livekit=warn,libwebrtc=warn"

Показ экрана кодируется VP9 — чётче текст при том же битрейте. Для сравнения кодеков кодек задаёт переменная окружения у того, кто показывает, до запуска клиента:

    $env:KIOTALK_SCREEN_CODEC = "vp8"    # vp9 (по умолчанию), vp8, av1 или h264
    cargo run -p kiotalk-client

Показ идёт в нативном разрешении источника, пока длинная сторона не больше 2560 (сверх — сжимается до 2560), поэтому подпись называет реальную высоту: «Экран: Анна, 1440p · VP9». Какой кодек запрошен, написано в журнале при старте показа: «показ экрана: …, запрошен кодек …». Если в сборке SDK нет кодировщика для выбранного кодека, показ идёт кодеком VP8, а в журнале клиента — предупреждение `no video encoder on this host`.

Сборка клиента под Windows — нативно, Windows-тулчейном (MSVC), в клоне репозитория на Windows-диске (сборка по UNC-пути не работает: `mt.exe` не берёт манифест по UNC). Пребилд libwebrtc лежит в `webrtc-prebuilt/win-x64-release` в корне репозитория (git'ом не tracked — при переносе на другую машину принести его с репозиторием); путь до него подставляет `.cargo/config.toml` через `LK_CUSTOM_WEBRTC`, отдельно указывать ничего не нужно. Исполняемый файл — `target\debug\kiotalk.exe` (имя бинарника — `kiotalk`, не `kiotalk-client`).

    cargo build -p kiotalk-client

На Windows 10 2004 и новее мониторы и окна захватываются через Windows Graphics Capture. Чтобы SDK выбрал его, клиент делает две вещи — без них захватчик молча откатывается на DXGI с предупреждениями `DxgiOutputDuplicator` в журнале:

- в потоке захвата и в потоке перечисления источников инициализируется COM (`crates/client/src/screen_capture.rs`): SDK инициализирует его только в своих потоках;
- в исполняемый файл встроен манифест совместимости с Windows 10 и 11 (`crates/client/windows.manifest`, встраивается в `crates/client/build.rs`): без него `GetVersionEx` отдаёт программе «Windows 8», и WGC для мониторов отбрасывается по версии.

Не всякое окно можно показать: например, «Безопасность Windows» WGC захватить не может. Такой показ не начинается, а окно встречи получает сообщение об ошибке.

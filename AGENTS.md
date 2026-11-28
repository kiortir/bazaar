# AGENTS.md — kiotalk

## Модель ветвления

В репозитории две постоянные ветки:

- **dev** — основная ветка разработки. Работа ведётся в фиче-ветках от dev
  (`feat/…`, `docs/…`); после проверки они сливаются обратно в dev.
- **master** — стабильные срезы, соответствуют состоянию продакшена
  (<service-domain>). Обновляется переносом проверенного состояния из dev.

Заведено 2026-11-25: master и dev стартуют с коммита 1c4fec1
(развёртывание шага 6 «Сервер» на проде, <service-domain>). Удалённого
репозитория нет — всё локальное.

## Соглашения по коду

Структура модулей и оформление зафиксированы в [conventions.md](conventions.md).
Для новых модулей обязательны; существующий код приводится к ним постепенно,
шагами из раздела «Миграция».

## Быстрые команды

- `cargo c` — быстрая проверка: check всего воркспейса, включая тесты (на тёплом
  кэше — секунды).
- `cargo cl` — clippy тем же охватом, короткий вывод.
- `cargo t` — тесты воркспейса; `cargo t -p kiotalk-client app::tests::` — точечно
  по пути теста.
- `cargo nt` — то же через nextest: параллельный запуск с изоляцией по процессам,
  компактный отчёт; по умолчанию предпочтителен для агента.
- `cargo nt visual_` — визуальная приёмка (правила вёрстки + снапшоты);
  `UPDATE_SNAPSHOTS=1` перед ней — перезаписать эталоны (bless, осознанно);
  `cargo nt visual_gallery` — HTML-альбом сцен (conventions.md, §5).
- `cargo nt-e2e` — интеграционная приёмка E2E (спека
  `docs/superpowers/specs/2026-11-27-kiotalk-e2e-scenarios-design.md`): сценарии
  «войти → комната → микрофон → показ → запись → выход» против контейнера
  livekit-server и настоящего сервиса ссылок. Нужен поднятый Docker Desktop;
  дефолтный `cargo nt` герметичен и сценарии не запускает. Зелёный прогон —
  перед слиянием dev → master.
- Порядок работы: `cargo c` → правки → `cargo c` → `cargo cl` → точечные тесты;
  перед коммитом — гейты из conventions.md (§19). Тесты не трогают сеть, аудио
  и файлы пользователя (conventions.md, §5) — запускать можно свободно.
- `cargo build --release` и `cargo clean` в рабочем цикле не используются:
  release собирается долго (LTO, codegen-units = 1), чистый target убивает
  инкрементальность. Первая полная сборка тяжёлая (libwebrtc из
  `webrtc-prebuilt/`, модель DeepFilterNet вшивается в бинарь) — это норма,
  а не ошибка.
- `cargo test -- --list` — оглавление поведения: имена тестов описывают сценарии.

## Карта репозитория

- `crates/client` — приложение (egui + tokio + LiveKit); `crates/core` — домен без
  тяжёлых зависимостей; `crates/link-service` — сервис ссылок (axum + sqlite).
- `webrtc-prebuilt/` — локальный пребилд libwebrtc; путь задаёт `.cargo/config.toml`
  (LK_CUSTOM_WEBRTC), привязки к абсолютным путям нет.
- `docs/superpowers/` — specs, plans, summaries по датам; `OPEN_WORK.md` — отложенная
  работа; `conventions.md` — соглашения по коду (обязательны).

## Настройка машины

- rustup (stable) + MSVC Build Tools; линкер rust-lld — часть тулчейна, отдельно не ставится.
- Инструменты: `cargo install --locked cargo-nextest cargo-audit cargo-deny cargo-machete samply`.
- Docker Desktop (движок WSL2) — для приёмки E2E (`cargo nt-e2e`): установить,
  запустить один раз и дождаться зелёного статуса движка (`docker info` отвечает).
  Первый прогон приёмки сам вытянет образ livekit-server (фиксированный тег).
- Исключения Defender (PowerShell от администратора): путь проекта, `~\.cargo`, `~\.rustup`.
- `git config core.hooksPath .githooks` — включить pre-commit гейт.
- `webrtc-prebuilt/` в .gitignore: скопировать с существующей машины или дать
  webrtc-sys-build скачать пребилд при первой сборке.

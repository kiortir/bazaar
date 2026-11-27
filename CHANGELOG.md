# Changelog

Формат — Keep a Changelog. Запись делается при выкатке состояния dev на master
(релиз на <service-domain>); до первого релиза всё копится в «Непристроенном».

## Непристроенное (Unreleased)

### Структура (conventions.md, §9–10)
- Группировка клиента по доменам: `session/` (recorder, indicator, stats),
  `share/` (capture, view, cursor, sender), `audio/` (capture, tract, devices,
  enhance), `ui/` (theme, toasts, widgets, screens: servers, connect + check,
  lobby, room + dialogs). Корни групп — оглавления без реэкспортов.
- Расщепление гигантов по швам: `app` → events/actions/window/tests,
  `session` → run/microphone/participants/screens/devices/recording/tests,
  `ui/screens/room` → texture/pickers/tests, `audio/enhance` → engine/stage,
  `core::recording` → wav/manifest/folder/tests, `link-service::http` →
  dto/gate/tests. Тесты гигантов — в соседних `tests.rs` (§5).

### Качество (conventions.md, §19)
- Канонический проход `cargo fmt` (max_width 120) и линт-долг 539 → 0:
  `cargo clippy --fix` (бэктики, `#[must_use]`, as_ptr) плюс ручной выжиг
  по категориям — SAFETY-комментарии в COM/WASAPI-коде показа и захвата,
  `# Errors`/`# Panics` в документации core и сервиса, касты отсчётов и
  координат под точечными `#[expect(…, reason)]`, `unwrap` перечисления
  источников заменён деградацией с записью в журнал.
- Pre-commit ужесточён: `cargo c` + `cargo cl -- -D warnings` +
  `cargo fmt --check` — гейт неснимаемый (§20).

### Инфраструктура
- Жёсткий clippy воркспейса (`pedantic` + restriction) и политика `#[expect]`-исключений
  с обязательным `reason` (conventions.md, §19).
- rust-lld как линкер MSVC; cargo-nextest (`cargo nt`); исключения Defender для проекта
  и кэшей cargo/rustup; алиасы `cargo c` / `cl` / `t` / `nt`.
- Ритуалы обслуживания (conventions.md, §20): ежемесячные cargo update, cargo-audit,
  cargo-deny, cargo-machete; pre-commit гейт `.githooks/`.
- Graceful shutdown сервиса ссылок: Ctrl+C доканчивает начатые запросы и честно
  закрывает SQLite.
- Property-тесты проводки (курсор, WAV-заголовок, ключ шифрования) и thiserror
  вместо ручных `impl Display`.

### Визуальная приёмка (conventions.md, §5)
- Каркас `ui/visual/`: offscreen-харнесс `egui_kittest` (1280×800, тема и
  замороженные анимации), правила вёрстки `no_overlaps` / `text_fits_container`
  (горизонталь) / `within_viewport`, по-сценные allowlist'ы с «почему».
- Реестр `inventory()` — 19 сцен на пяти экранах (`servers`, `connect`, `lobby`,
  `room`, `shell`); снапшоты со строгим сравнением — эталоны в
  `crates/client/assets/golden/`, bless — только `UPDATE_SNAPSHOTS=1`,
  артефакты падения — в temp; галерея — `cargo nt visual_gallery`,
  HTML-альбом в temp.

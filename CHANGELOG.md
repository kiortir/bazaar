# Changelog

Формат — Keep a Changelog. Запись делается при выкатке состояния dev на master
(релиз на <service-domain>); до первого релиза всё копится в «Непристроенном».

## Непристроенное (Unreleased)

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

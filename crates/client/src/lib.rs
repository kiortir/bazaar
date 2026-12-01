//! Pub-фасад крейта (conventions.md §8, миграция §10 шаг 3): вход для интеграционной
//! приёмки `kiotalk-e2e` (спека 2026-11-27-e2e) и будущих примеров без `#[path]`.
//! Реэкспортов нет (§2): использование — через полный путь `kiotalk_client::…`.

// В тестах разворачивать ошибки — норма (conventions.md, раздел 11).
#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "тесты намеренно разворачивают ошибки и паникуют на ожидаемом"
    )
)]

pub mod api;
pub mod app;
pub mod audio;
// Временная заглушка, снято в У6; `pub` — ради примеров (§6 — фасад).
pub mod compat;
pub mod session;
pub mod share;
pub mod ui;

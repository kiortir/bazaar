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
pub mod meetings;
#[cfg(windows)]
pub mod recognition;
pub mod session;
pub mod share;
pub mod transfer;
pub mod ui;
pub mod update;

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

pub mod auth;
pub mod config;
pub mod devices;
pub mod http;
pub mod ident;
pub mod inputs;
pub mod jobs;
pub mod presence;
pub mod serve;
pub mod sqlite;
pub mod store;
pub mod tokens;
pub mod workers;

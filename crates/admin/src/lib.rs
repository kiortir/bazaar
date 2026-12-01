//! Административная командная строка `kiotalk-admin` (спека У3, раздел 5):
//! локальные команды у базы и команды по API под учёткой администратора.

#![cfg_attr(
    test,
    expect(
        clippy::unwrap_used,
        reason = "в тестах падение — и есть проверка; разрешение крейтовым заголовком, как в link-service"
    )
)]

pub mod api;
pub mod cli;
pub mod error;
pub mod local;
pub mod transport;

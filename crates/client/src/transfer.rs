//! Передача через отдельный канал без подключения к комнате.
#[cfg(windows)]
pub mod direct;
#[cfg(windows)]
pub mod payload;
pub mod route;

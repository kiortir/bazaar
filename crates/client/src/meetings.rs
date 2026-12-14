//! Локальные данные встреч вне жизненного цикла комнаты.

#[cfg(windows)]
pub mod agents;
#[cfg(windows)]
pub(crate) mod cache;
pub mod journal;
#[cfg(windows)]
pub(crate) mod keys;

//! Локальное распознавание. Рабочий процесс получает только подготовленную дорожку.
pub mod bundle;
#[cfg(windows)]
pub mod process;
pub mod protocol;

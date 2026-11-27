//! Манифест записи: состояние (`Status`), причина прерывания (`InterruptReason`),
//! формат дорожек и содержимое `manifest.json`.

use std::time::SystemTime;

use serde::Serialize;
use std::{
    io,

};

/// Состояние записи в манифесте.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Recording,
    Complete,
    Interrupted,
}

/// Почему запись прервалась.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    DiskFull,
    WriteError,
}

impl InterruptReason {
    /// Причина ошибки записи: закончилось место на диске или что-то ещё.
    pub fn of(error: &io::Error) -> Self {
        // Windows: ERROR_HANDLE_DISK_FULL и ERROR_DISK_FULL; Unix: ENOSPC.
        #[cfg(windows)]
        let disk_full = matches!(error.raw_os_error(), Some(39 | 112));
        #[cfg(not(windows))]
        let disk_full = error.raw_os_error() == Some(28);
        if disk_full {
            Self::DiskFull
        } else {
            Self::WriteError
        }
    }
}

/// Формат файлов дорожек, как он записан в манифесте.
#[derive(Debug, Serialize)]
pub struct AudioFormat {
    pub format: &'static str,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
}

/// Одна дорожка в манифесте.
#[derive(Debug, Serialize)]
pub struct Participant {
    pub file: String,
    pub name: String,
    pub identity: String,
    /// Время появления дорожки в записи, UTC.
    pub joined_at: String,
    /// Время выхода участника, UTC; `None`, пока он в записи.
    pub left_at: Option<String>,
}

/// Содержимое `manifest.json`.
#[derive(Debug, Serialize)]
pub struct Manifest {
    pub format_version: u32,
    pub room: String,
    pub status: Status,
    /// Причина прерывания; `None`, если запись не прерывалась.
    pub interrupted_reason: Option<InterruptReason>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub audio: AudioFormat,
    pub participants: Vec<Participant>,
}


/// Текст `manifest.json` с отступами.
pub(crate) fn manifest_text(manifest: &Manifest) -> io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(manifest).map_err(io::Error::other)
}

/// Время UTC в манифесте: `2026-11-23T12:00:00Z`.
pub(crate) fn rfc3339(at: SystemTime) -> String {
    humantime::format_rfc3339_seconds(at).to_string()
}

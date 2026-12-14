//! Манифест записи: состояние (`Status`), причина прерывания (`InterruptReason`),
//! формат дорожек и содержимое `manifest.json`.

use std::{collections::HashSet, io, time::SystemTime};

use serde::{Deserialize, Serialize};

use super::{SAMPLE_RATE, folder::safe_file_name};

/// Состояние записи в манифесте.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Recording,
    Complete,
    Interrupted,
}

/// Почему запись прервалась.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    DiskFull,
    WriteError,
}

impl InterruptReason {
    /// Причина ошибки записи: закончилось место на диске или что-то ещё.
    #[must_use]
    pub fn of(error: &io::Error) -> Self {
        // Windows: ERROR_HANDLE_DISK_FULL и ERROR_DISK_FULL; Unix: ENOSPC.
        #[cfg(windows)]
        let disk_full = matches!(error.raw_os_error(), Some(39 | 112));
        #[cfg(not(windows))]
        let disk_full = error.raw_os_error() == Some(28);
        if disk_full { Self::DiskFull } else { Self::WriteError }
    }
}

/// Формат файлов дорожек, как он записан в манифесте.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AudioFormat {
    pub format: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
}

/// Одна дорожка в манифесте.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Participant {
    pub track_id: String,
    /// Монотонное смещение начала файла от старта записи, в отсчётах 48 кГц.
    pub offset_samples: u64,
    /// Число отсчётов на момент последнего обновления заголовка.
    pub sample_count: u64,
    pub file: String,
    pub name: String,
    pub identity: String,
    /// Время появления дорожки в записи, UTC.
    pub joined_at: String,
    /// Время выхода участника, UTC; `None`, пока он в записи.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub left_at: Option<String>,
}

/// Содержимое `manifest.json`.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub format_version: u32,
    pub recording_id: String,
    pub duration_ms: u64,
    pub room: String,
    pub status: Status,
    /// Причина прерывания; `None`, если запись не прерывалась.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub interrupted_reason: Option<InterruptReason>,
    pub started_at: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub ended_at: Option<String>,
    pub audio: AudioFormat,
    pub participants: Vec<Participant>,
}

/// Предел целых в контрактах, которые читают также JS-клиенты.
pub(crate) const MAX_INTEGER: u64 = (1 << 53) - 1;

pub(crate) fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.chars().count() <= 256
}

pub(super) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "неполные или повреждённые данные записи")
}

impl AudioFormat {
    pub(super) fn supported(&self) -> bool {
        self.format == "wav" && self.sample_rate == SAMPLE_RATE && self.channels == 1 && self.bits == 16
    }
}

pub(super) fn valid_filename(name: &str) -> bool {
    name.strip_suffix(".wav").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
    }) && safe_file_name(name) == name
}

impl Manifest {
    /// Проверяет метаданные итогового v2. Готовность файлов отдельно проверяет `seal::open`.
    ///
    /// # Errors
    /// Ошибка при незавершённой записи, неверной шкале, повторе дорожки или небезопасном имени.
    pub fn validate(&self) -> io::Result<()> {
        let timestamp = |value: &str| humantime::parse_rfc3339(value).is_ok();
        if self.format_version != 2
            || self.status != Status::Complete
            || self.interrupted_reason.is_some()
            || !valid_id(&self.recording_id)
            || !valid_id(&self.room)
            || !self.audio.supported()
            || !timestamp(&self.started_at)
            || !self.ended_at.as_deref().is_some_and(timestamp)
            || !(1..=MAX_INTEGER).contains(&self.duration_ms)
            || self.participants.is_empty()
        {
            return Err(invalid());
        }
        let mut files = HashSet::new();
        let mut tracks = HashSet::new();
        for track in &self.participants {
            if !valid_id(&track.track_id)
                || !tracks.insert(&track.track_id)
                || !valid_filename(&track.file)
                || !files.insert(track.file.to_ascii_lowercase())
                || !valid_id(&track.identity)
                || !valid_id(&track.name)
                || !timestamp(&track.joined_at)
                || !track.left_at.as_deref().is_some_and(timestamp)
                || track.offset_samples > MAX_INTEGER
                || !(1..=MAX_INTEGER).contains(&track.sample_count)
                || (track.offset_samples + track.sample_count).div_ceil(48) > self.duration_ms
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

/// Текст `manifest.json` с отступами.
pub(crate) fn manifest_text(manifest: &Manifest) -> io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(manifest).map_err(io::Error::other)
}

/// Время UTC в манифесте: `2026-11-23T12:00:00Z`.
pub(crate) fn rfc3339(at: SystemTime) -> String {
    humantime::format_rfc3339_seconds(at).to_string()
}

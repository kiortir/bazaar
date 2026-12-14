//! Явное локальное открытие старой записи. В v1 смещение известно
//! с точностью до секунды, идентификатора общей записи у неё нет.

use std::{collections::HashSet, io, path::Path};

use serde::Deserialize;

use super::{
    folder::safe_file_name,
    manifest::{AudioFormat, InterruptReason, Status, invalid},
    seal,
    wav::samples_in,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Legacy {
    format_version: u32,
    pub room: String,
    status: Status,
    interrupted_reason: Option<InterruptReason>,
    pub started_at: String,
    pub ended_at: String,
    audio: AudioFormat,
    pub participants: Vec<LegacyTrack>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyTrack {
    pub file: String,
    pub identity: String,
    pub name: String,
    pub joined_at: String,
    pub left_at: Option<String>,
    #[serde(skip)]
    pub approximate_offset_samples: u64,
    #[serde(skip)]
    pub sample_count: u64,
}

/// Читает v1 без изменения файлов. Не даёт подтверждения для общей публикации.
///
/// # Errors
/// Неверный формат, прерывание записи, некорректные даты или повреждённый WAV.
pub fn open(folder: &Path) -> io::Result<Legacy> {
    let mut old: Legacy = serde_json::from_slice(&seal::manifest_bytes(folder)?).map_err(|_| invalid())?;
    let time = |s: &str| humantime::parse_rfc3339(s).map_err(|_| invalid());
    let start = time(&old.started_at)?;
    let end = time(&old.ended_at)?;
    if old.format_version != 1
        || old.status != Status::Complete
        || old.interrupted_reason.is_some()
        || !old.audio.supported()
        || old.participants.is_empty()
        || end < start
    {
        return Err(invalid());
    }
    let mut names = HashSet::new();
    for track in &mut old.participants {
        let joined = time(&track.joined_at)?;
        let left = track.left_at.as_deref().map(time).transpose()?.unwrap_or(end);
        if joined > left
            || left > end
            || !Path::new(&track.file)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
            || safe_file_name(&track.file) != track.file
            || !names.insert(track.file.to_lowercase())
        {
            return Err(invalid());
        }
        track.approximate_offset_samples = samples_in(joined.duration_since(start).map_err(|_| invalid())?);
        track.sample_count = seal::samples(&folder.join(&track.file))?;
    }
    Ok(old)
}

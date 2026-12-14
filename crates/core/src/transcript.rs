//! Общая шкала времени и итог встречи. Распознавание не определяет говорящего,
//! имя и учётная запись берутся из соответствующей дорожки.

pub mod export;
pub mod worker;

use std::collections::{HashMap, HashSet};

use crate::recording::{
    SAMPLE_RATE,
    manifest::{MAX_INTEGER, Manifest, valid_id},
};
use serde::{Deserialize, Serialize};
use worker::TrackResult;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum TranscriptError {
    #[error("Неверные данные записи или задания")]
    InvalidInput,
    #[error("Неверный ответ модуля распознавания")]
    InvalidReply,
    #[error("Ответ относится к другому запросу или дорожке")]
    WrongRequest,
    #[error("Получены не все дорожки или части ответа")]
    Incomplete,
    #[error("Время реплики вне дорожки или записи")]
    OutOfBounds,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Cpu,
    Cuda,
    Vulkan,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Ru,
    Auto,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Engine {
    pub build: String,
    pub model: String,
    pub backend: Backend,
    pub language: Language,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Revision {
    pub server_id: String,
    pub meeting_id: String,
    pub revision: u64,
    pub input_hash: String,
    pub author_id: String,
    pub performer_id: String,
    pub engine: Engine,
}

impl Revision {
    fn valid(&self) -> bool {
        [
            &self.server_id,
            &self.meeting_id,
            &self.author_id,
            &self.performer_id,
            &self.engine.build,
            &self.engine.model,
        ]
        .iter()
        .all(|value| valid_id(value))
            && (1..=MAX_INTEGER).contains(&self.revision)
            && self.input_hash.len() == 64
            && self
                .input_hash
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    }
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ready,
    NoSpeech,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Segment {
    pub track_id: String,
    pub account_id: String,
    pub name: String,
    pub segment_index: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Transcript {
    format_version: u32,
    #[serde(flatten)]
    pub revision: Revision,
    pub recording_id: String,
    pub duration_ms: u64,
    pub status: Status,
    pub segments: Vec<Segment>,
}

impl Transcript {
    /// Повторная проверка после расшифровки. Манифест у получателя может отсутствовать.
    ///
    /// # Errors
    /// Недопустимые поля, нарушенная шкала времени, подмена говорящего внутри дорожки
    /// или противоречие между статусом и репликами.
    pub fn validate(&self) -> Result<(), TranscriptError> {
        if self.format_version != 1
            || !self.revision.valid()
            || !valid_id(&self.recording_id)
            || !(1..=MAX_INTEGER).contains(&self.duration_ms)
            || (self.status == Status::NoSpeech) != self.segments.is_empty()
        {
            return Err(TranscriptError::InvalidInput);
        }
        let mut indices = HashSet::new();
        let mut authors = HashMap::new();
        let mut previous = None;
        for s in &self.segments {
            let order = (s.start_ms, &s.track_id, s.segment_index);
            let author = (&s.account_id, &s.name);
            if !valid_id(&s.track_id)
                || !valid_id(&s.account_id)
                || !valid_id(&s.name)
                || s.text.trim().is_empty()
                || s.text.chars().count() > 8192
                || s.segment_index as u64 > MAX_INTEGER
                || !indices.insert((&s.track_id, s.segment_index))
                || authors.insert(&s.track_id, author).is_some_and(|old| old != author)
                || previous.is_some_and(|p| p >= order)
            {
                return Err(TranscriptError::InvalidInput);
            }
            if s.start_ms >= s.end_ms || s.end_ms > self.duration_ms {
                return Err(TranscriptError::OutOfBounds);
            }
            previous = Some(order);
        }
        Ok(())
    }
}

/// После проверки манифеста значения не превышают 2^53−1.
/// Деление до умножения исключает переполнение, половину округляем вверх.
fn milliseconds(samples: u64) -> u64 {
    let per_ms = u64::from(SAMPLE_RATE) / 1000;
    (samples + per_ms / 2) / per_ms
}

/// Только сведения о говорящем и шкале времени. Для переданного комплекта
/// не нужны местные пути, имена файлов и прочие поля записи.
pub struct SpeakerTrack<'a> {
    pub track_id: &'a str,
    pub identity: &'a str,
    pub name: &'a str,
    pub offset_samples: u64,
    pub sample_count: u64,
}

fn append(
    segments: &mut Vec<Segment>,
    track: &SpeakerTrack<'_>,
    result: TrackResult,
    duration_ms: u64,
) -> Result<(), TranscriptError> {
    let offset = milliseconds(track.offset_samples);
    let length = milliseconds(track.sample_count);
    for (index, local) in result.segments.into_iter().enumerate() {
        if local.start_ms >= local.end_ms || local.end_ms > length + 1 || offset + local.end_ms > duration_ms + 1 {
            return Err(TranscriptError::OutOfBounds);
        }
        let start_ms = offset + local.start_ms;
        let end_ms = (offset + local.end_ms).min(duration_ms);
        if start_ms >= end_ms {
            return Err(TranscriptError::OutOfBounds);
        }
        let text = local.text.trim();
        if !text.is_empty() {
            segments.push(Segment {
                track_id: track.track_id.to_owned(),
                account_id: track.identity.to_owned(),
                name: track.name.to_owned(),
                segment_index: index,
                start_ms,
                end_ms,
                text: text.to_owned(),
            });
        }
    }
    Ok(())
}

/// Собирает одну версию текста из подтверждённых ответов всех дорожек.
/// Манифест берётся из проверенной записи. Право на публикацию проверяется отдельно.
///
/// # Errors
/// Повтор или пропуск дорожки, неверные данные записи, выход реплик за допустимое время.
pub fn assemble(
    manifest: &Manifest,
    revision: Revision,
    results: Vec<TrackResult>,
) -> Result<Transcript, TranscriptError> {
    manifest.validate().map_err(|_| TranscriptError::InvalidInput)?;
    assemble_tracks(
        &manifest.recording_id,
        manifest.duration_ms,
        manifest.participants.iter().map(|p| SpeakerTrack {
            track_id: &p.track_id,
            identity: &p.identity,
            name: &p.name,
            offset_samples: p.offset_samples,
            sample_count: p.sample_count,
        }),
        revision,
        results,
    )
}

/// Собирает реплики из уже проверенных дорожек без обращения к файлам.
/// # Errors
/// Некорректная шкала времени, имя, повтор или пропуск ответа.
pub fn assemble_tracks<'a>(
    recording_id: &str,
    duration_ms: u64,
    tracks: impl IntoIterator<Item = SpeakerTrack<'a>>,
    revision: Revision,
    results: Vec<TrackResult>,
) -> Result<Transcript, TranscriptError> {
    if !revision.valid() || !valid_id(recording_id) || !(1..=MAX_INTEGER).contains(&duration_ms) {
        return Err(TranscriptError::InvalidInput);
    }
    let mut pending = HashMap::new();
    for track in tracks {
        if !valid_id(track.track_id)
            || !valid_id(track.identity)
            || !valid_id(track.name)
            || track
                .offset_samples
                .checked_add(track.sample_count)
                .is_none_or(|end| end > MAX_INTEGER || milliseconds(end) > duration_ms + 1)
            || pending.insert(track.track_id, track).is_some()
        {
            return Err(TranscriptError::InvalidInput);
        }
    }
    let mut requests = HashSet::new();
    let mut segments = Vec::new();
    for result in results {
        let track = pending
            .remove(result.track_id.as_str())
            .ok_or(TranscriptError::WrongRequest)?;
        if !requests.insert(result.request_id.clone()) {
            return Err(TranscriptError::WrongRequest);
        }
        append(&mut segments, &track, result, duration_ms)?;
    }
    if !pending.is_empty() {
        return Err(TranscriptError::Incomplete);
    }
    segments
        .sort_by(|a, b| (a.start_ms, &a.track_id, a.segment_index).cmp(&(b.start_ms, &b.track_id, b.segment_index)));
    Ok(Transcript {
        format_version: 1,
        revision,
        recording_id: recording_id.to_owned(),
        duration_ms,
        status: if segments.is_empty() {
            Status::NoSpeech
        } else {
            Status::Ready
        },
        segments,
    })
}

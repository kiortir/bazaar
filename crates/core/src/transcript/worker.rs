//! Ответ отдельного процесса. Разбор прямо в строгие структуры исключает
//! перезапись повторяющихся ключей при промежуточном преобразовании в JSON Value.

use serde::Deserialize;

use super::{TranscriptError, valid_id};

const MAX_MESSAGE: usize = 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LocalSegment {
    pub(super) start_ms: u64,
    pub(super) end_ms: u64,
    pub(super) text: String,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Reply {
    Segments {
        protocol: u32,
        request_id: String,
        track_id: String,
        part: usize,
        segments: Vec<LocalSegment>,
    },
    Result {
        protocol: u32,
        request_id: String,
        track_id: String,
        language: String,
        parts: usize,
        segments: Vec<LocalSegment>,
    },
}

/// Получается только после успешного финального ответа с совпадающим запросом.
#[derive(Debug)]
pub struct TrackResult {
    pub(super) request_id: String,
    pub(super) track_id: String,
    pub(super) segments: Vec<LocalSegment>,
}

impl TrackResult {
    /// Текст проверенного ответа для локального самотеста распознавателя.
    pub fn texts(&self) -> impl Iterator<Item = &str> {
        self.segments.iter().map(|segment| segment.text.as_str())
    }

    /// Принимает сообщения segments (нумерация с нуля) и завершающий result
    /// либо один result с полным массивом.
    ///
    /// # Errors
    /// Чужой или незавершённый ответ, дубли, пропущенные части и неверный формат.
    pub fn read<'a>(
        request_id: &str,
        track_id: &str,
        messages: impl IntoIterator<Item = &'a [u8]>,
    ) -> Result<Self, TranscriptError> {
        if !valid_id(request_id) || !valid_id(track_id) {
            return Err(TranscriptError::InvalidInput);
        }
        let mut collected = Vec::new();
        let mut next = 0;
        let mut complete = false;
        for bytes in messages {
            if complete || bytes.len() > MAX_MESSAGE {
                return Err(TranscriptError::InvalidReply);
            }
            let reply: Reply = serde_json::from_slice(bytes).map_err(|_| TranscriptError::InvalidReply)?;
            let (protocol, request, track, segments) = match reply {
                Reply::Segments {
                    protocol,
                    request_id,
                    track_id,
                    part,
                    segments,
                } => {
                    if part != next || segments.is_empty() {
                        return Err(TranscriptError::Incomplete);
                    }
                    next += 1;
                    (protocol, request_id, track_id, segments)
                }
                Reply::Result {
                    protocol,
                    request_id,
                    track_id,
                    language,
                    parts,
                    segments,
                } => {
                    if parts != next || (parts > 0 && !segments.is_empty()) {
                        return Err(TranscriptError::Incomplete);
                    }
                    if !(2..=3).contains(&language.len()) || !language.bytes().all(|b| b.is_ascii_lowercase()) {
                        return Err(TranscriptError::InvalidReply);
                    }
                    complete = true;
                    (protocol, request_id, track_id, segments)
                }
            };
            if protocol != 1
                || segments
                    .iter()
                    .any(|segment| segment.text.is_empty() || segment.text.chars().count() > 8192)
            {
                return Err(TranscriptError::InvalidReply);
            }
            if request != request_id || track != track_id {
                return Err(TranscriptError::WrongRequest);
            }
            collected.extend(segments);
        }
        if !complete {
            return Err(TranscriptError::Incomplete);
        }
        Ok(Self {
            request_id: request_id.to_owned(),
            track_id: track_id.to_owned(),
            segments: collected,
        })
    }
}

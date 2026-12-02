//! Список участников встречи: строки для окна из событий комнаты и публикаций треков.

use std::collections::HashSet;

use livekit::prelude::*;

use super::ParticipantRow;

/// Собирает список участников: первым идёт сам участник, остальные — по имени.
pub(crate) fn participants_list(
    local_identity: &str,
    local_name: &str,
    local_microphone_on: bool,
    speaking: &HashSet<String>,
    remote_rows: &[ParticipantRow],
) -> Vec<ParticipantRow> {
    let mut rows: Vec<ParticipantRow> = remote_rows
        .iter()
        .cloned()
        .map(|mut row| {
            row.speaking = speaking.contains(&row.identity);
            row
        })
        .collect();
    rows.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.identity.cmp(&b.identity))
    });
    rows.insert(
        0,
        ParticipantRow {
            identity: local_identity.to_string(),
            name: local_name.to_string(),
            is_self: true,
            speaking: speaking.contains(local_identity),
            microphone_on: local_microphone_on,
            screen_on: false,
            screen_codec: String::new(),
        },
    );
    rows
}

/// Готовит отправку списка в UI: `None`, когда `next` совпадает с уже отправленным `last`
/// (состав и порядок), иначе копия `next`. Сравнение — обычное `==` на срезах.
pub(crate) fn participants_diff(
    last: Option<&[ParticipantRow]>,
    next: &[ParticipantRow],
) -> Option<Vec<ParticipantRow>> {
    if last == Some(next) {
        return None;
    }
    Some(next.to_vec())
}

/// Добавляет участника в конец списка или обновляет имя уже знакомого.
pub(crate) fn upsert_row(rows: &mut Vec<ParticipantRow>, identity: &str, name: &str) {
    match rows.iter_mut().find(|row| row.identity == identity) {
        Some(row) => row.name = name.to_string(),
        None => rows.push(ParticipantRow {
            identity: identity.to_string(),
            name: name.to_string(),
            is_self: false,
            speaking: false,
            microphone_on: false,
            screen_on: false,
            screen_codec: String::new(),
        }),
    }
}

/// Запоминает публикацию экрана участника. Подписку не трогает: выравнивает её `sync_subscriptions`.
pub(crate) fn note_screen(rows: &mut [ParticipantRow], identity: &str, publication: &RemoteTrackPublication) {
    if publication.source() == TrackSource::Screenshare {
        set_screen_state(rows, identity, Some(codec_name(&publication.mime_type())));
    }
}

/// Записывает, показывает ли участник экран и каким кодеком. Публикации не экрана не считаются.
pub(crate) fn set_screen_state(rows: &mut [ParticipantRow], identity: &str, codec: Option<&str>) {
    if let Some(row) = rows.iter_mut().find(|row| row.identity == identity) {
        row.screen_on = codec.is_some();
        row.screen_codec = codec.unwrap_or_default().to_string();
    }
}

/// Имя кодека из типа публикации: `video/VP8` даёт `VP8`.
pub(crate) fn codec_name(mime_type: &str) -> &str {
    mime_type.rsplit('/').next().unwrap_or(mime_type)
}

/// Записывает состояние одной публикации участника. Публикации не микрофона не считаются.
pub(crate) fn set_microphone_state(rows: &mut [ParticipantRow], identity: &str, source: TrackSource, active: bool) {
    if source != TrackSource::Microphone {
        return;
    }
    if let Some(row) = rows.iter_mut().find(|row| row.identity == identity) {
        row.microphone_on = active;
    }
}

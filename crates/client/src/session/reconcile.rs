//! Сверка списка участников с моментальным снимком комнаты: чистая функция, без сети и аудио.

use std::collections::HashSet;

use super::ParticipantRow;

/// Состояние участника из источника (комнаты), с которым сверяется список окна.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "снапшот строит цикл событий сессии: подключение идёт в следующих задачах плана"
    )
)]
pub(crate) struct ParticipantSnapshot {
    pub identity: String,
    pub name: String,
    pub microphone_on: bool,
    pub screen_on: bool,
    /// Показывает ли участник экран; `None` — не показывает.
    pub screen_codec: Option<String>,
}

/// Приводит строки окна к снапшоту комнаты. Удаляет строки отсутствующих (возвращая их
/// `identity` в порядке строк), обновляет существующие до снапшота, добавляет новых
/// (`is_self: false, speaking: false`). `speaking` и порядок существующих строк не трогает:
/// это состояние окна, источнику о нём неизвестное.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "сверку вызывает цикл событий сессии: подключение идёт в следующих задачах плана"
    )
)]
pub(crate) fn reconcile(rows: &mut Vec<ParticipantRow>, present: &[ParticipantSnapshot]) -> Vec<String> {
    let present_identities: HashSet<&str> = present.iter().map(|snapshot| snapshot.identity.as_str()).collect();
    // Сначала удаления: строки, чьих identity нет среди присутствующих, уходят из списка.
    let mut gone = Vec::new();
    rows.retain(|row| {
        if present_identities.contains(row.identity.as_str()) {
            true
        } else {
            gone.push(row.identity.clone());
            false
        }
    });
    // Затем обновления и добавления: идём по снапшотам в их порядке.
    for snapshot in present {
        match rows.iter_mut().find(|row| row.identity == snapshot.identity) {
            Some(row) => {
                row.name.clone_from(&snapshot.name);
                row.microphone_on = snapshot.microphone_on;
                row.screen_on = snapshot.screen_on;
                row.screen_codec = snapshot.screen_codec.clone().unwrap_or_default();
            }
            None => rows.push(ParticipantRow {
                identity: snapshot.identity.clone(),
                name: snapshot.name.clone(),
                is_self: false,
                speaking: false,
                microphone_on: snapshot.microphone_on,
                screen_on: snapshot.screen_on,
                screen_codec: snapshot.screen_codec.clone().unwrap_or_default(),
            }),
        }
    }
    gone
}

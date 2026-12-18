//! Свой микрофон на стороне сессии: решение по приказу (`mic_action`), опции публикации
//! и тап уровня для индикатора окна. Публикация с переговорками живёт в работнике
//! (`mic_worker`); «выключение» — мгновенная заглушка публикации: трек остаётся
//! в комнате, включение снимает заглушку тем же путём.

use std::sync::Arc;

use livekit::options::AudioEncoding;
use livekit::prelude::*;

use crate::audio::level::LevelMeter;
use crate::audio::tract::MicTract;

/// События приходят с задержкой. Сверяем и дорожку, и её состояние в комнате
/// перед изменением записи и индикатора своего микрофона.
pub(crate) fn mic_echo_matches(
    published: Option<&TrackSid>,
    event_sid: &TrackSid,
    current_muted: Option<bool>,
    event_muted: bool,
) -> bool {
    published == Some(event_sid) && current_muted == Some(event_muted)
}

/// Индикатор следит только за эфиром. Заглушка оставляет тракт живым,
/// но закрывает индикатор, чтобы после включения уровень начинался с нуля.
#[expect(clippy::expect_used, reason = "инвариант: публикация без живого тракта не бывает")]
pub(crate) fn sync_level_tap(tract: Option<&MicTract>, published: bool, meter: &mut Option<Arc<LevelMeter>>) {
    level_tap_follows(published, meter, || {
        tract.expect("публикация есть — тракт жив").level_meter()
    });
}

/// Повторное подтверждение публикации не должно сбрасывать уровень.
pub(crate) fn level_tap_follows(
    published: bool,
    meter: &mut Option<Arc<LevelMeter>>,
    open: impl FnOnce() -> Arc<LevelMeter>,
) {
    if published {
        meter.get_or_insert_with(open);
    } else {
        *meter = None;
    }
}

/// Решение по приказу микрофона: чистая функция состояния — без `Room`, проверяется тестами.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum MicAction {
    /// Мгновенно снять заглушку с опубликованного трека.
    Unmute,
    /// Менять нечего: приказ повторяет состояние.
    Idle,
    /// Опубликовать живой тракт: новый `LocalAudioTrack` поверх существующего источника.
    Publish,
    /// Стартовать новый тракт и опубликовать его.
    StartAndPublish,
    /// Мгновенно заглушить опубликованный трек, не снимая его.
    Mute,
}

/// Что делать с микрофоном по приказу `on` при текущем состоянии: `published` — трек в комнате,
/// `has_tract` — живой тракт, `muted` — стоит ли заглушка на публикации.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "сигнатура задана спекой: чистая таблица истинности, каждый bool — её колонка"
)]
pub(crate) fn mic_action(on: bool, published: bool, has_tract: bool, muted: bool) -> MicAction {
    // Публикация без тракта (`published` при `has_tract == false`) — нарушенный инвариант
    // «published ⇒ tract жив», его поддерживают все писатели `run.rs`. Машина на такой ввод
    // всё равно отвечает согласованно: включение без заглушки — Idle (публиковать нечего
    // и так опубликовано), выключение глушит висящую публикацию.
    match (on, published, has_tract, muted) {
        (true, true, _, true) => MicAction::Unmute,
        (true, true, _, false) | (false, true, _, true) | (false, false, _, _) => MicAction::Idle,
        (true, false, true, _) => MicAction::Publish,
        (true, false, false, _) => MicAction::StartAndPublish,
        (false, true, _, false) => MicAction::Mute,
    }
}

/// Параметры публикации микрофона. DTX выключен: в тишине кодировщик работает и посылает,
/// начало фразы после паузы не восстанавливается с нуля (проба A2). Потолок 64 кбит/с —
/// запас на некомпенсированный шум микрофона, как у Discord (проба A3). Канальность
/// не задаётся — моно, как у источника.
pub(crate) fn microphone_publish_options() -> TrackPublishOptions {
    TrackPublishOptions {
        source: TrackSource::Microphone,
        dtx: false,
        audio_encoding: Some(AudioEncoding { max_bitrate: 64_000 }),
        ..Default::default()
    }
}

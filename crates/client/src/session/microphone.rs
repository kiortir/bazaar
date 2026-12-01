//! Свой микрофон на стороне сессии: публикация тракта в комнату и тап уровня
//! для индикатора окна. «Выключение» — мгновенная заглушка публикации: трек
//! остаётся в комнате, включение снимает заглушку тем же путём.

use livekit::options::AudioEncoding;
use livekit::prelude::*;

use crate::audio::devices::LevelMeter;
use crate::audio::tract::MicTract;

/// Сливает кадры тапа тракта в накопитель уровня и возвращает уровень 0…1. Кадров не было —
/// уровень продолжает спадать (индикатор не замирает); тапа нет — ноль.
pub(crate) fn drain_level(tap: Option<&std::sync::mpsc::Receiver<Vec<i16>>>, meter: &mut LevelMeter) -> f32 {
    let mut frames = 0;
    if let Some(tap) = tap {
        while let Ok(samples) = tap.try_recv() {
            meter.push(&samples);
            frames += 1;
        }
    }
    if frames == 0 {
        meter.push(&[]);
    }
    meter.level()
}

/// Тап уровня следует за эфиром, а не за трактом: «выключение» оставляет и тракт,
/// и публикацию, но индикатор показывает то, что в эфире. Вызывается после каждой
/// смены публикации, заглушки или тракта.
#[expect(
    clippy::expect_used,
    reason = "инвариант: публикация без живого тракта не бывает — разбор в тестах level_tap_follows"
)]
pub(crate) fn sync_level_tap(
    tract: Option<&MicTract>,
    published: bool,
    tap: &mut Option<std::sync::mpsc::Receiver<Vec<i16>>>,
    meter: &mut LevelMeter,
) {
    level_tap_follows(published, tap, meter, || {
        tract.expect("публикация есть — тракт жив").add_tap()
    });
}

/// Ядро «тап следует за публикацией» без самого тракта (настоящий тракт для теста требует захват
/// аудиоустройства): тап переоткрывается, когда микрофон в эфире, а тапа нет; вне эфира тапа нет,
/// накопитель сброшен.
pub(crate) fn level_tap_follows(
    published: bool,
    tap: &mut Option<std::sync::mpsc::Receiver<Vec<i16>>>,
    meter: &mut LevelMeter,
    open: impl FnOnce() -> std::sync::mpsc::Receiver<Vec<i16>>,
) {
    if !published {
        *tap = None;
        *meter = LevelMeter::default();
    } else if tap.is_none() {
        *tap = Some(open());
    }
}

/// Разовый приказ микрофону: устройство, режим тракта, включённость и каналы, куда тракт
/// и шумоподавление сообщают об отказах.
pub(crate) struct MicSwitch<'a> {
    pub(crate) device: Option<String>,
    pub(crate) enhanced_noise_suppression: bool,
    pub(crate) failures: &'a tokio::sync::mpsc::UnboundedSender<String>,
    pub(crate) enhanced_failures: &'a tokio::sync::mpsc::UnboundedSender<String>,
    pub(crate) on: bool,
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

/// Публикует трек микрофона по решению `mic_action`; заглушки (`Mute`/`Unmute`) цикл делает
/// сам — синхронно на публикации, без этой функции. `muted` — текущая заглушка публикации:
/// она входит в решение, пока функция жива (переезд публикации в работника — задача 5).
/// Трек создаётся из собственного тракта (`MicTract`): встроенная обработка SDK выключена,
/// обработка — в тракте.
pub(crate) async fn set_microphone(
    room: &Room,
    tract: &mut Option<MicTract>,
    published: &mut Option<TrackSid>,
    muted: bool,
    switch: MicSwitch<'_>,
) -> Result<(), String> {
    let MicSwitch {
        device,
        enhanced_noise_suppression,
        failures,
        enhanced_failures,
        on,
    } = switch;
    match mic_action(on, published.is_some(), tract.is_some(), muted) {
        MicAction::Idle | MicAction::Unmute | MicAction::Mute => Ok(()),
        MicAction::Publish => {
            let Some(existing) = tract.as_ref() else { return Ok(()) }; // недостижимо по машине состояний
            let audio_track = LocalAudioTrack::create_audio_track("microphone", existing.rtc_source());
            let publication = room
                .local_participant()
                .publish_track(LocalTrack::Audio(audio_track), microphone_publish_options())
                .await
                .map_err(|error| error.to_string())?;
            *published = Some(publication.sid());
            Ok(())
        }
        MicAction::StartAndPublish => {
            let new_tract = MicTract::start(
                device,
                enhanced_noise_suppression,
                failures.clone(),
                enhanced_failures.clone(),
            )?;
            let audio_track = LocalAudioTrack::create_audio_track("microphone", new_tract.rtc_source());
            match room
                .local_participant()
                .publish_track(LocalTrack::Audio(audio_track), microphone_publish_options())
                .await
            {
                Ok(publication) => {
                    *tract = Some(new_tract);
                    *published = Some(publication.sid());
                    Ok(())
                }
                Err(error) => {
                    drop(new_tract);
                    Err(error.to_string())
                }
            }
        }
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

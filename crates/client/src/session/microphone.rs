//! Свой микрофон на стороне сессии: публикация тракта в комнату и тап уровня
//! для индикатора окна.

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

/// Тап уровня следует за трактом: у нового тракта новый тап, без тракта тапа нет и накопитель
/// сброшен. `replaced` — тракт заменён новым при живом тапе (републикация микрофона после
/// снятия): прежний тап смотрит на брошенный тракт и кадров больше не приносит. Вызывается
/// после каждой смены тракта.
#[expect(
    clippy::expect_used,
    reason = "инвариант: замыкание зовётся только при живом тракте — разбор в level_tap_follows"
)]
pub(crate) fn sync_level_tap(
    tract: Option<&MicTract>,
    replaced: bool,
    tap: &mut Option<std::sync::mpsc::Receiver<Vec<i16>>>,
    meter: &mut LevelMeter,
) {
    level_tap_follows(tract.is_some(), replaced, tap, meter, || {
        tract.expect("тракт есть: тап открывается у него").add_tap()
    });
}

/// Ядро «тап следует за трактом» без самого тракта (настоящий тракт для теста требует захват
/// аудиоустройства): тап переоткрывается, когда его нет или когда тракт заменён (`replaced`);
/// без тракта тапа нет, накопитель сброшен.
pub(crate) fn level_tap_follows(
    has_tract: bool,
    replaced: bool,
    tap: &mut Option<std::sync::mpsc::Receiver<Vec<i16>>>,
    meter: &mut LevelMeter,
    open: impl FnOnce() -> std::sync::mpsc::Receiver<Vec<i16>>,
) {
    if !has_tract {
        *tap = None;
        *meter = LevelMeter::default();
    } else if replaced || tap.is_none() {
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

/// Публикует или снимает трек микрофона; `Ok(true)` — установлен новый тракт (републикация
/// микрофона после снятия): прежний брошен, тапу уровня нужен новый. Трек создаётся из
/// собственного тракта (`MicTract`): встроенная обработка SDK выключена, обработка — в тракте.
pub(crate) async fn set_microphone(
    room: &Room,
    tract: &mut Option<MicTract>,
    published: &mut Option<TrackSid>,
    switch: MicSwitch<'_>,
) -> Result<bool, String> {
    let MicSwitch {
        device,
        enhanced_noise_suppression,
        failures,
        enhanced_failures,
        on,
    } = switch;
    let installed = match (on, published.clone()) {
        (true, None) => {
            let new_tract = MicTract::start(
                device,
                enhanced_noise_suppression,
                failures.clone(),
                enhanced_failures.clone(),
            )?;
            let audio_track = LocalAudioTrack::create_audio_track("microphone", new_tract.rtc_source());
            let publication = match room
                .local_participant()
                .publish_track(LocalTrack::Audio(audio_track), microphone_publish_options())
                .await
            {
                Ok(publication) => publication,
                Err(error) => {
                    drop(new_tract);
                    return Err(error.to_string());
                }
            };
            *tract = Some(new_tract);
            *published = Some(publication.sid());
            true
        }
        (false, Some(sid)) => {
            room.local_participant()
                .unpublish_track(&sid)
                .await
                .map_err(|error| error.to_string())?;
            *tract = None;
            *published = None;
            false
        }
        _ => false,
    };
    Ok(installed)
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

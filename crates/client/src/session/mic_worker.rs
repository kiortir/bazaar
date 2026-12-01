//! Фоновый работник микрофона: старт тракта и публикация идут вне цикла событий.
//! Цикл ставит приказ (`MicJob`) и принимает исход (`MicOutcome`), ничего не ожидая:
//! переговорка публикации и открывающий захват делаются в задаче работника.

use livekit::prelude::*;
use tokio::sync::mpsc::UnboundedSender;

use crate::audio::tract::MicTract;
use crate::session::microphone::microphone_publish_options;

/// Разовый приказ работнику: что публиковать и в каком состоянии оставить трек.
/// «Выключено» — трек публикуется и сразу глушится (решение 7.1 спеки): первое
/// включение по кнопке проходит без переговорки.
pub(crate) enum MicJob {
    /// Опубликовать источник живого тракта (`rtc_source` клонируется — захват не трогается).
    Publish { source: RtcAudioSource, on: bool },
    /// Поднять свежий тракт (захват открывается в `spawn_blocking`) и опубликовать его.
    StartAndPublish {
        device: Option<String>,
        enhanced: bool,
        on: bool,
    },
}

/// Исход работника: что стало с трактом и публикацией. `error` — приказ не выполнен,
/// кнопке и очереди цикла нужен факт; успешный исход несёт `sid` (и `tract` — если
/// работник его поднимал).
pub(crate) struct MicOutcome {
    pub(crate) on: bool,
    pub(crate) tract: Option<MicTract>,
    pub(crate) sid: Option<TrackSid>,
    pub(crate) error: Option<String>,
}

/// Запускает приказ в стороне от цикла событий: публикация с переговорками и подъём
/// тракта живут в задаче работника, её исход уходит в `result`. Каналы отказов — те же,
/// что слушает цикл: неисправность тракта или устройства приводит в движение машину
/// восстановления смерти тракта (снятие публикации, уведомление).
pub(crate) fn spawn_mic_job(
    job: MicJob,
    lp: LocalParticipant,
    failures: UnboundedSender<String>,
    enhanced_failures: UnboundedSender<String>,
    result: UnboundedSender<MicOutcome>,
) {
    tokio::spawn(async move {
        match job {
            MicJob::Publish { source, on } => {
                let track = LocalAudioTrack::create_audio_track("microphone", source);
                publish_and_report(lp, track, on, None, &result).await;
            }
            MicJob::StartAndPublish { device, enhanced, on } => {
                // Захват открывается до возврата: блокирующий вызов — в отдельном потоке,
                // иначе цикл событий встал бы в WASAPI вместе с работником. Канал отказов
                // клонируется до задачи: им же работник сообщает о неисправности тракта.
                let start_failures = failures.clone();
                let started = tokio::task::spawn_blocking(move || {
                    MicTract::start(device, enhanced, start_failures, enhanced_failures)
                })
                .await;
                match started {
                    Ok(Ok(new_tract)) => {
                        let track = LocalAudioTrack::create_audio_track("microphone", new_tract.rtc_source());
                        publish_and_report(lp, track, on, Some(new_tract), &result).await;
                    }
                    // Устройство не открылось: отказ и в канал отказов — цикл приводит
                    // тракт и список в порядок, как при смерти тракта.
                    Ok(Err(error)) => tract_failed(on, error, &failures, &result),
                    Err(error) => {
                        tract_failed(
                            on,
                            format!("старт тракта микрофона прерван: {error}"),
                            &failures,
                            &result,
                        );
                    }
                }
            }
        }
    });
}

/// Публикует готовый трек, ставит заглушку по приказу и возвращает исход. Поднятый
/// ради публикации тракт, публикацию не дождался, бросается — его захват останавливается.
async fn publish_and_report(
    lp: LocalParticipant,
    audio_track: LocalAudioTrack,
    on: bool,
    tract: Option<MicTract>,
    result: &UnboundedSender<MicOutcome>,
) {
    match lp
        .publish_track(LocalTrack::Audio(audio_track), microphone_publish_options())
        .await
    {
        Ok(publication) => {
            let sid = publication.sid();
            // Заглушка ставится сразу после публикации: вход с «выключено» появляется
            // в комнате с уже заглушенным треком. Глушится дескриптор из переговорки:
            // повторный поиск мог не найти публикацию и молча оставить трек открытым.
            if on {
                publication.unmute();
            } else {
                publication.mute();
            }
            let _ = result.send(MicOutcome {
                on,
                tract,
                sid: Some(sid),
                error: None,
            });
        }
        Err(error) => {
            drop(tract);
            let _ = result.send(MicOutcome {
                on,
                tract: None,
                sid: None,
                error: Some(error.to_string()),
            });
        }
    }
}

/// Неисправность тракта или устройства: причина уходит и в канал отказов — цикл
/// обрабатывает её как смерть тракта, — и в исход работника: кнопке и очереди
/// приказов нужен факт.
fn tract_failed(on: bool, error: String, failures: &UnboundedSender<String>, result: &UnboundedSender<MicOutcome>) {
    let _ = failures.send(error.clone());
    let _ = result.send(MicOutcome {
        on,
        tract: None,
        sid: None,
        error: Some(error),
    });
}

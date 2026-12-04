//! Фоновый работник микрофона: старт тракта и публикация идут вне цикла событий.
//! Цикл ставит приказ (`MicJob`) и принимает исход (`MicOutcome`), ничего не ожидая:
//! переговорка публикации и открывающий захват делаются в задаче работника.

use livekit::prelude::*;
use std::future::Future;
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

impl MicJob {
    /// Приказ «включить» — он же флаг исхода: нужен присмотру при панике работника.
    fn on(&self) -> bool {
        match self {
            MicJob::Publish { on, .. } | MicJob::StartAndPublish { on, .. } => *on,
        }
    }
}

/// Ведёт работу работника под присмотром: паника внутренней задачи — не исчезнувший
/// исход, а отказ в канале результата: `mic_busy` в цикле снимается, кнопка и очередь
/// живут (OW-13). `catch_unwind` не нужен: `JoinHandle` сам возвращает `Err` на панике.
/// (виден тестам сессии: sibling-модуль `tests` проверяет синтетический исход).
pub(super) async fn supervise(
    on: bool,
    work: impl Future<Output = ()> + Send + 'static,
    result: UnboundedSender<MicOutcome>,
) {
    if let Err(error) = tokio::spawn(work).await {
        // Причина — в журнал (текст паники из `JoinError`), пользователю — человеческий
        // текст: слово «паника» ему ничего не говорит.
        log::error!("микрофон: работник прерван паникой: {error}");
        let _ = result.send(MicOutcome {
            on,
            tract: None,
            sid: None,
            error: Some("внутренний сбой работника микрофона".to_string()),
        });
    }
}

/// Запускает приказ в стороне от цикла событий: публикация с переговорками и подъём
/// тракта живут в задаче работника, её исход уходит в `result`. Работа идёт под
/// присмотром (`supervise`): паника работника доходит до цикла как отказ. Каналы
/// отказов — те же, что слушает цикл: неисправность устройства при старте тракта
/// сообщается исходом (`tract_failed`), смерть живого тракта — каналом отказов.
pub(crate) fn spawn_mic_job(
    job: MicJob,
    lp: LocalParticipant,
    failures: UnboundedSender<String>,
    enhanced_failures: UnboundedSender<String>,
    result: UnboundedSender<MicOutcome>,
) {
    let on = job.on();
    // Результат клонируется для будущего: оригинал нужен присмотру — синтетический
    // исход при панике уходит в тот же канал.
    let job_result = result.clone();
    tokio::spawn(supervise(
        on,
        async move {
            match job {
                MicJob::Publish { source, on } => {
                    let track = LocalAudioTrack::create_audio_track("microphone", source);
                    publish_and_report(lp, track, on, None, &job_result).await;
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
                            publish_and_report(lp, track, on, Some(new_tract), &job_result).await;
                        }
                        // Устройство не открылось: отказ уходит только в исход работника —
                        // тракта нет, машину смерти трогать нечем (один нотис, OW-13).
                        Ok(Err(error)) => tract_failed(on, error, &job_result),
                        Err(error) => {
                            tract_failed(on, format!("старт тракта микрофона прерван: {error}"), &job_result);
                        }
                    }
                }
            }
        },
        result,
    ));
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

/// Неисправность тракта или устройства при старте: причина уходит только в исход
/// работника — тракта ещё нет, машине смерти ловить нечего, двойной нотис («Не
/// удалось включить…» + «Микрофон недоступен…») не нужен; кнопку и список
/// участников восстанавливает ветвь исхода в цикле.
/// (виден тестам сессии: sibling-модуль `tests` проверяет «один нотис»).
pub(super) fn tract_failed(on: bool, error: String, result: &UnboundedSender<MicOutcome>) {
    let _ = result.send(MicOutcome {
        on,
        tract: None,
        sid: None,
        error: Some(error),
    });
}

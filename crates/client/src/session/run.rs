//! Цикл встречи: подключение к комнате и select-петля событий, команд и таймеров.
//! Монолит по замыслу (conventions.md, раздел 4): все ветви петли делят состояние.

use std::{
    collections::HashSet,
    path::PathBuf,
    time::{Duration, Instant},
};

use anyhow::Context;
use kiotalk_core::recording::manifest::InterruptReason;
use livekit::e2ee::{
    E2eeOptions, EncryptionType,
    key_provider::{KeyProvider, KeyProviderOptions},
};
use livekit::prelude::*;
use tokio::sync::mpsc;

use crate::audio::devices::LevelMeter;
use crate::audio::tract::MicTract;
use crate::session::devices::{DevicesReport, device_lists};
use crate::session::indicator::{self, Recorders, Signal};
use crate::session::mic_worker::{MicJob, MicOutcome, spawn_mic_job};
use crate::session::microphone::{MicAction, drain_level, mic_action, sync_level_tap};
use crate::session::participants::{
    codec_name, note_screen, participants_diff, participants_list, set_microphone_state, set_screen_state, upsert_row,
};
use crate::session::reconcile::{ParticipantSnapshot, reconcile};
use crate::session::recorder::Recorder;
use crate::session::recording::{
    Announcer, interruption_is_current, interruption_notice, recording_stopped_notice, stop_recording,
};
use crate::session::screens::{frames_stalled, local_shares_screen, stop_share, sync_subscriptions};
use crate::session::stats::{INTERVAL, Journal};
use crate::share::capture::{self, NOT_CONNECTED, ScreenShare};
use crate::share::cursor;
use crate::share::view::{PreviewSink, Viewer, Watch};

use super::{
    ANNOUNCE, ANNOUNCE_FLUSH, AUDIO_UNAVAILABLE, CHOICE_GRACE, CLOSE_TIMEOUT, CONNECTION_CONNECTED, CONNECTION_LOST,
    CURSOR_REPAINT, DEVICES_REFRESH, DUPLICATE_IDENTITY_NOTICE, Device, JoinParams, LEVEL_TICK, ParticipantRow,
    RECORD_STOP_TIMEOUT, RecordingState, SHARE_STOP_TIMEOUT, SOURCE_GONE_NOTICE, SOURCES_TIMEOUT,
    SOURCES_TIMEOUT_NOTICE, SessionCommand, SessionSink, Sharing, Target, UiEvent, WATCH_STALL, WarmMic,
};

/// Так часто список участников сверяется со снимком комнаты: расхождение с истиной живёт
/// не дольше тика, даже если событие о нём потерялось.
const RECONCILE_INTERVAL: Duration = Duration::from_secs(5);

/// Подключается к комнате и обслуживает встречу, пока не случится `End`.
#[expect(
    clippy::too_many_arguments,
    reason = "запуск встречи собирает разрозненные параметры; сворачивать их в struct — отдельный шаг"
)]
#[expect(
    clippy::too_many_lines,
    reason = "select-петля встречи — монолит по замыслу (conventions.md §4), состояние общее между ветвями"
)]
pub(crate) async fn run(
    params: JoinParams,
    target: &Target,
    microphone_on: bool,
    enhanced_noise_suppression_on: bool,
    warm: Option<WarmMic>,
    audio: Option<std::sync::Arc<PlatformAudio>>,
    sink: SessionSink,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
    session: u64,
) -> anyhow::Result<()> {
    let SessionSink {
        events: tx,
        repaint,
        frame,
        screen,
        cursor,
        preview,
        preview_target,
    } = sink;
    let key_provider = KeyProvider::with_shared_key(KeyProviderOptions::default(), params.key);
    let mut options = RoomOptions::default();
    // Режим одного peer connection (дефолт SDK 0.12) портит переговоры: SDK подмешивает
    // stereo=1 в fmtp opus своих офферов, а сервер на новые аудио-строки отвечает своими
    // параметрами (с usedtx=1 у микрофона, без stereo). На payload type 111 в группе BUNDLE
    // оказываются два разных набора параметров — libwebrtc фиксирует коллизию кодеков
    // (RFC 8843) на каждой ре-неготиации: публикация микрофона, подписка на чужой микрофон.
    // Пока проверка не фатальна (field trial WebRTC-SdpBundlePayloadTypeCollisionCheck
    // выключен), переговоры завершаются, но журнал засоряется ошибками INVALID_PARAMETER,
    // а при включении проверки связь рвалась бы. Старый путь с двумя peer connections
    // (дефолт браузерных клиентов LiveKit) этих коллизий не создаёт.
    options.single_peer_connection = false;
    options.encryption = Some(E2eeOptions {
        encryption_type: EncryptionType::Gcm,
        key_provider,
    });
    let (room, mut events) = Room::connect(&params.url, &params.token, options)
        .await
        .context("не удалось подключиться к серверу")?;
    room.e2ee_manager().set_enabled(true);

    // Платформенное аудио приходит из приложения (`App::shared_audio`, одно на всё
    // приложение) и переживает сессию: ронять его здесь нельзя — teardown отключает
    // аудиоподсистему целиком, и лобби зависает на следующем запросе устройств
    // (инцидент 2026-11-27). Без неё встреча продолжается, но без микрофона.
    // Сообщения о старте копятся и уходят окну после `Connected`: пока встреча не открылась,
    // окно их не показывает.
    let mut notices: Vec<String> = Vec::new();
    if audio.is_none() {
        notices.push("Аудиоустройства недоступны: списки устройств и вывод звука не работают".to_string());
    }

    // Идентификатор публикации трека микрофона. Трек публикуется всегда (решение 7.1:
    // «выключено» — это заглушка, а не снятие трека), нет публикации — публикация ещё
    // в работе у работника или потеряна в отказе.
    let mut published: Option<TrackSid> = None;
    // Заглушка публикации: «выключение» не снимает трек, а глушит его мгновенно.
    // «Микрофон включён» = `published.is_some() && !mic_muted`. Вход задаёт целевое
    // состояние: трек публикуется всегда (решение 7.1), заглушка — когда выключен.
    let mut mic_muted = !microphone_on;
    // Тёплый тракт из лобби: захват и обработка уже идут. Устройство сессии — устройство
    // тракта: выбор в комнате совпадает с выбором приложения, и пришедшее после входа
    // `SelectMicrophone` не перезапускает захват заново.
    let (warm_device, warm_tract) = match warm {
        Some(WarmMic { device, tract }) => (device, Some(tract)),
        None => (None, None),
    };
    let mut microphone: Option<String> = warm_device;
    let mut tract: Option<MicTract> = warm_tract;
    let mut enhanced_noise_suppression = enhanced_noise_suppression_on;
    // Уровень своего микрофона: тап обработанных кадров тракта и накопитель уровня.
    let mut level_tap: Option<std::sync::mpsc::Receiver<Vec<i16>>> = None;
    let mut level_meter = LevelMeter::default();
    let mut level_sent = 0.0f32;
    // Ошибки тракта приходят из его задачи: захват не открылся, устройство исчезло на ходу.
    let (tract_failed_tx, mut tract_failed_rx) = mpsc::unbounded_channel::<String>();
    // Ошибки улучшенного шумоподавления: тракт продолжает работать на RNNoise.
    let (enhanced_failed_tx, mut enhanced_failed_rx) = mpsc::unbounded_channel::<String>();
    // Отказы тёплого тракта уходили в лобби: перепривязываем каналы на сессию — машина
    // восстановления (снятие публикации, уведомление, новый тракт на следующем включении)
    // работает как для своих трактов. Не перепривязалась — тракт умер на передаче: роняем,
    // следующее включение стартует свежий тракт; причина уже в журнале лобби.
    if let Some(warm) = tract.as_ref()
        && warm
            .rewire_failures(tract_failed_tx.clone(), enhanced_failed_tx.clone())
            .is_err()
    {
        tract = None;
    }
    // Комната открывается сразу, не дожидаясь микрофона: старт тракта и переговорки
    // публикации занимают доли секунды, и окно, ждущее `Connected`, воспринимало бы
    // их как «вход с задержкой». Состояние микрофона доедет с `send_participants!`
    // после публикации.
    let _ = tx.send(UiEvent::Connected {
        room: target.room_name.clone(),
    });
    // Микрофонный работник: публикация и подъём тракта живут вне цикла — цикл только
    // ставит приказы и принимает исходы (шаблон переключения вывода: флаг «идёт»,
    // очередь «последний выигрывает», канал результата). Входная публикация — обе,
    // «включён» и «выключен» заглушенным треком (решения 7.1, 7.8), — уходит работнику
    // строго после старта цикла: одноразовый приказ в `initial_mic_*`.
    let (initial_mic_tx, mut initial_mic_rx) = mpsc::unbounded_channel::<MicJob>();
    let (mic_result_tx, mut mic_result_rx) = mpsc::unbounded_channel::<MicOutcome>();
    // Входная публикация уже в полёте у работника: до её исхода пути публикации
    // встают в очередь, мгновенные заглушки применяются сразу.
    let mut mic_busy = true;
    let mut mic_queued: Option<bool> = None;
    // Выбор устройства и улучшенное шумоподавление, пришедшие, пока работник строит
    // или держит тракт: применяются к вернувшемуся тракту (решение 7.9).
    let mut deferred_mic_device: Option<String> = None;
    let mut deferred_enhanced: Option<bool> = None;
    // Кнопке — оптимистичное состояние при входе: включённый микрофон «в процессе»,
    // выключенный уже совпадает с целью.
    let _ = tx.send(UiEvent::Microphone {
        on: microphone_on,
        pending: microphone_on,
    });
    let initial_job = if let Some(existing) = tract.as_ref() {
        MicJob::Publish {
            source: existing.rtc_source(),
            on: microphone_on,
        }
    } else {
        MicJob::StartAndPublish {
            device: microphone.clone(),
            enhanced: enhanced_noise_suppression,
            on: microphone_on,
        }
    };
    let _ = initial_mic_tx.send(initial_job);
    sync_level_tap(
        tract.as_ref(),
        published.is_some() && !mic_muted,
        &mut level_tap,
        &mut level_meter,
    );

    for notice in notices {
        let _ = tx.send(UiEvent::Notice(notice));
    }

    let local = room.local_participant();
    let local_identity = local.identity().to_string();
    let local_name = local.name();
    let mut speaking: HashSet<String> = HashSet::new();
    let mut remote_rows: Vec<ParticipantRow> = Vec::new();
    let mut output: Option<String> = None;
    let mut recording: Option<Recorder> = None;
    // Своё переподключение сервер показывает как выход и повторный вход остальных: пока оно
    // идёт, их файлы не закрываются.
    let mut reconnecting = false;
    let mut recorders = Recorders::default();
    let mut share: Option<ScreenShare> = None;
    // Запуск показа идёт в стороне от цикла сессии: захватчик ждёт первый кадр, публикация —
    // подтверждение сервера. Здесь ждёт его результат.
    let (share_started_tx, mut share_started_rx) = mpsc::unbounded_channel();
    let mut share_starting: Option<tokio::task::JoinHandle<()>> = None;
    // Поколение показа: растёт при каждом принятом старте — stale-события прежнего
    // показа окно отбрасывает по метке.
    let mut share_generation: u64 = 0;
    // «Прекратить», нажатое во время запуска: свежий показ останавливается, как только запустится.
    let mut stop_share_when_started = false;
    let mut viewer: Option<Viewer> = None;
    let mut watch = Watch::default();
    // Момент, когда выбор в «Смотрю» сбросится, если показывающий не вернётся после переподключения.
    let mut choice_check_at: Option<tokio::time::Instant> = None;
    // Сторож застоя кадров: предупреждение — раз за эпизод застоя.
    let mut stall_logged = false;
    // Момент последнего сигнала о подписке: развороты разводятся по тикам.
    let mut last_sub_signal: Option<Instant> = None;
    // Поток захвата сообщает сюда, когда показываемый монитор или окно исчезли.
    let (capture_failed_tx, mut capture_failed_rx) = mpsc::unbounded_channel();
    // Передатчик живёт, пока работает сессия: приёмник не закрывается, когда записи нет.
    let (interrupted_tx, mut interrupted_rx) = mpsc::unbounded_channel();
    let announcer = Announcer::start(&room);

    let mut devices_tick = tokio::time::interval_at(tokio::time::Instant::now() + DEVICES_REFRESH, DEVICES_REFRESH);
    let mut reconcile_tick =
        tokio::time::interval_at(tokio::time::Instant::now() + RECONCILE_INTERVAL, RECONCILE_INTERVAL);
    let mut announce_tick = tokio::time::interval(ANNOUNCE);
    // Журнал входящего звука: раз в INTERVAL по каждому чужому микрофону строка
    // уровня debug о потерях, джиттере и сокрытиях (спека A1).
    let mut sound_tick = tokio::time::interval(INTERVAL);
    let mut level_tick = tokio::time::interval(LEVEL_TICK);
    let mut sound_journal = Journal::default();
    // Списки устройств приходят из фоновой задачи: синхронный вызов ADM — это
    // блокирующий `webrtc::BlockingCall`, который в гонке с teardown комнаты не
    // обслуживается навсегда (инцидент 2026-11-27, два дампа). Петля встречи не может
    // стоять в нём: в ней живут участники, команды и выход — иначе зависший запрос
    // оставляет в комнате «призрака» и делает неработающими команды окна.
    let (devices_tx, mut devices_rx) =
        mpsc::unbounded_channel::<(Vec<Device>, Vec<Device>, Option<String>, Option<String>)>();
    let mut devices_pending = false;
    // Последний отправленный отчёт: состав списков и выбор. Отчёт уходит при изменении
    // любого из них: состав сам по себе — недостаточное условие, смена выбора при прежнем
    // составе тоже должна доходить до окна.
    let mut devices_report = DevicesReport::default();
    // Переключение устройства вывода уходит в сторону по той же причине: ADM-вызов.
    // Последний клик побеждает: пока переключение в полёте, свежий выбор ждёт своей
    // очереди в `output_queued`.
    let (output_tx, mut output_rx) = mpsc::unbounded_channel::<(String, Result<(), String>)>();
    let mut output_pending = false;
    let mut output_queued: Option<String> = None;
    macro_rules! request_devices {
        () => {
            match &audio {
                None => {
                    // Подсистемы нет: как в прежнем синхронном пути — один пустой отчёт.
                    let empty: (Vec<Device>, Vec<Device>) = (Vec::new(), Vec::new());
                    devices_report.send_if_changed(&tx, &empty, microphone.as_deref(), output.as_deref());
                }
                Some(audio) => {
                    if !devices_pending {
                        devices_pending = true;
                        let audio = std::sync::Arc::clone(audio);
                        let devices_tx = devices_tx.clone();
                        tokio::spawn(async move {
                            let arrival = tokio::task::spawn_blocking(move || device_lists(Some(&audio)))
                                .await
                                .unwrap_or_else(|error| {
                                    log::warn!("перечисление устройств прервано: {error}");
                                    (Vec::new(), Vec::new(), None, None)
                                });
                            let _ = devices_tx.send(arrival);
                        });
                    }
                }
            }
        };
    }
    macro_rules! start_output_switch {
        ($id:expr) => {
            match &audio {
                None => {
                    let _ = tx.send(UiEvent::Notice(format!(
                        "Не удалось переключить устройство вывода: {AUDIO_UNAVAILABLE}"
                    )));
                }
                Some(audio) => {
                    if output_pending {
                        output_queued = Some($id);
                    } else {
                        output_pending = true;
                        let audio = std::sync::Arc::clone(audio);
                        let output_tx = output_tx.clone();
                        tokio::spawn(async move {
                            let device = $id.clone();
                            let result = tokio::task::spawn_blocking(move || {
                                audio.switch_playout_device(&PlayoutDeviceId::from_unchecked_guid(&device))
                            })
                            .await
                            .map_err(|error| error.to_string())
                            .and_then(|switched| switched.map_err(|error| error.to_string()));
                            let _ = output_tx.send(($id, result));
                        });
                    }
                }
            }
        };
    }
    request_devices!();

    // Список участников уходит в UI диффом: `last_sent` — то, что окно уже видело.
    // `send_participants!` шлёт событие, только если список изменился; `force` —
    // форс-откат оптимистичной строки, дифф его не видит; оба запоминают отправленное.
    let mut last_sent: Option<Vec<ParticipantRow>> = None;
    macro_rules! send_participants {
        () => {
            send_participants!(false)
        };
        (force) => {
            send_participants!(true)
        };
        ($force:expr) => {
            let next = participants_list(
                &local_identity,
                &local_name,
                published.is_some() && !mic_muted,
                &speaking,
                &remote_rows,
            );
            if $force {
                let _ = tx.send(UiEvent::Participants(next.clone()));
                last_sent = Some(next);
            } else if let Some(rows) = participants_diff(last_sent.as_deref(), &next) {
                let _ = tx.send(UiEvent::Participants(rows));
                last_sent = Some(next);
            }
        };
    }
    macro_rules! send_recorders {
        () => {
            let _ = tx.send(UiEvent::Recorders(recorders.names()));
        };
    }
    // Фактическое состояние микрофона — кнопке: она оптимистична на клике, сессия
    // подтверждает его или возвращает на факт («в процессе» снят).
    macro_rules! send_microphone {
        () => {
            let _ = tx.send(UiEvent::Microphone {
                on: published.is_some() && !mic_muted,
                pending: false,
            });
        };
    }
    // Приказ микрофону по кнопке: мгновенные заглушки — в цикле, пути публикации —
    // в работника (кнопка «в процессе», очередь «последний выигрывает»).
    macro_rules! apply_microphone {
        ($on:expr) => {
            // Включение во время переподключения публикует трек в мёртвую комнату:
            // после восстановления связи микрофон остаётся выключенным. Заглушки —
            // локальные операции на живой публикации, соединение им не нужно.
            if $on && published.is_none() && room.connection_state() != ConnectionState::Connected {
                let _ = tx.send(UiEvent::Notice("Не удалось включить микрофон: соединение восстанавливается".to_string()));
                // Приказ не принят: кнопка осталась в оптимистичном состоянии — на факт.
                send_microphone!();
            } else {
                match mic_action($on, published.is_some(), tract.is_some(), mic_muted) {
                    MicAction::Idle => {
                        // Работник ещё несёт публикацию, глушить нечего: команда
                        // «выключить» доедет с исходом — слитый приказ поставит заглушку
                        // по живой публикации. Мгновенного факта в этом окне нет —
                        // он придёт по исходу работника или слива очереди.
                        if mic_busy && published.is_none() {
                            mic_queued = Some($on);
                        } else {
                            send_microphone!();
                        }
                    }
                    MicAction::Unmute => {
                        // Публикация на месте: заглушка снимается мгновенно, без переговорок.
                        if let Some(publication) =
                            published.as_ref().and_then(|sid| local.get_track_publication(sid))
                        {
                            publication.unmute();
                        }
                        mic_muted = false;
                        // Эфир вернулся: запись своего микрофона продолжается тем же
                        // тапом, что и при публикации (включение при идущей записи).
                        if let (Some(recording), Some(tract)) = (&mut recording, &tract) {
                            if let Err(error) = recording.attach_local(tract.add_tap()) {
                                log::warn!("запись своего микрофона: {error}");
                            }
                        }
                        send_microphone!();
                    }
                    MicAction::Mute => {
                        if let Some(publication) =
                            published.as_ref().and_then(|sid| local.get_track_publication(sid))
                        {
                            publication.mute();
                        }
                        mic_muted = true;
                        // Эфир кончился: заглушенный трек комната не слышит, и запись
                        // его не ведёт — то же, что при снятии публикации.
                        if let Some(recording) = &mut recording {
                            recording.detach(&local_identity);
                        }
                        send_microphone!();
                    }
                    MicAction::Publish | MicAction::StartAndPublish => {
                        if mic_busy {
                            // Работник занят: побеждает последний приказ.
                            mic_queued = Some($on);
                        } else {
                            // Публикация с переговорками не мгновенна: кнопка «в процессе».
                            mic_busy = true;
                            let _ = tx.send(UiEvent::Microphone { on: $on, pending: true });
                            let job = if let Some(existing) = tract.as_ref() {
                                MicJob::Publish {
                                    source: existing.rtc_source(),
                                    on: $on,
                                }
                            } else {
                                MicJob::StartAndPublish {
                                    device: microphone.clone(),
                                    enhanced: enhanced_noise_suppression,
                                    on: $on,
                                }
                            };
                            spawn_mic_job(
                                job,
                                local.clone(),
                                tract_failed_tx.clone(),
                                enhanced_failed_tx.clone(),
                                mic_result_tx.clone(),
                            );
                        }
                    }
                }
            }
        };
    }
    // Задача приёма стартует, как только у выбранного экрана есть трек: событие о подписке
    // могло прийти раньше выбора, и тогда второго события не будет.
    macro_rules! sync_screens {
        () => {
            if let Some(track) = sync_subscriptions(&room, &watch, &mut last_sub_signal) {
                if viewer.is_none() {
                    viewer = Some(Viewer::start(
                        track,
                        frame.clone(),
                        screen.clone(),
                        repaint.clone(),
                    ));
                }
            }
        };
    }
    macro_rules! stop_viewing {
        () => {
            drop(viewer.take());
            frame.clear();
            screen.set(None);
            cursor.clear();
            let _ = tx.send(UiEvent::Watching(watch.identity().map(str::to_string)));
        };
    }
    // Приём чужого экрана сбрасывается, но выбор и последний кадр остаются: показ того же
    // показывающего может вернуться, а до смены выбора кадр стоит в области по спецификации.
    macro_rules! detach_viewing {
        () => {
            drop(viewer.take());
            if let Some(identity) = watch.identity() {
                cursor.forget(identity);
            }
        };
    }
    // Смена выбора: кадр прежнего экрана не должен остаться на месте нового.
    macro_rules! switch_watching {
        () => {
            drop(viewer.take());
            frame.clear();
            screen.set(None);
            sync_screens!();
            let _ = tx.send(UiEvent::Watching(watch.identity().map(str::to_string)));
        };
    }
    macro_rules! end_share {
        () => {
            share = None;
            let _ = tx.send(UiEvent::Sharing {
                state: Sharing::Idle,
                generation: share_generation,
            });
        };
    }
    // Сверка списка с комнатой: ряды приводятся к снимку, ушедшие получают те же эффекты
    // выхода, что и при `ParticipantDisconnected`. `speaking` не трогается: его истина —
    // `ActiveSpeakersChanged` (решение 4), снимку она неизвестна.
    macro_rules! apply_reconcile {
        () => {
            let present = snapshot_present(&room);
            let removed = reconcile(&mut remote_rows, &present);
            for identity in removed {
                // Показывающий ушёл: приём сбрасывается, выбор и последний кадр остаются.
                if watch.identity() == Some(identity.as_str()) {
                    detach_viewing!();
                    // Показывающий ушёл: образцы его курсора больше не нужны.
                    cursor.forget(&identity);
                }
                // Пишущий ушёл: его индикатор больше не показывают.
                recorders.stopped(&identity);
                if let Some(recording) = &mut recording {
                    recording.detach(&identity);
                    // Пока переподключаемся сами, остальные на самом деле в комнате:
                    // их файлы продолжаются, а пауза в них — тишина.
                    if !reconnecting {
                        recording.left(&identity);
                    }
                }
            }
            send_participants!();
            send_recorders!();
        };
    }

    let end = loop {
        tokio::select! {
            event = events.recv() => {
                let Some(event) = event else {
                    break End::Lost(CONNECTION_LOST.to_string());
                };
                match event {
                    RoomEvent::ConnectionStateChanged(state) => {
                        let was_reconnecting = reconnecting;
                        reconnecting = state == ConnectionState::Reconnecting;
                        let _ = tx.send(UiEvent::ConnectionChanged(connection_state_text(state).to_string()));
                        // Выбор в «Смотрю» держится после переподключения, только если показывающий
                        // вернулся с экраном; проверка отложена — участники приходят не сразу.
                        if state == ConnectionState::Connected && was_reconnecting {
                            choice_check_at = Some(tokio::time::Instant::now() + CHOICE_GRACE);
                        }
                    }
                    RoomEvent::ActiveSpeakersChanged { speakers } => {
                        speaking = speakers.iter().map(|speaker| speaker.identity().to_string()).collect();
                        send_participants!();
                    }
                    RoomEvent::Connected { participants_with_tracks } => {
                        for (participant, publications) in participants_with_tracks {
                            let identity = participant.identity().to_string();
                            upsert_row(&mut remote_rows, &identity, &participant.name());
                            for publication in publications {
                                let active = !publication.is_muted();
                                set_microphone_state(&mut remote_rows, &identity, publication.source(), active);
                                note_screen(&mut remote_rows, &identity, &publication);
                            }
                        }
                        // Зритель вошёл, когда показ уже идёт: включаемся на него сразу,
                        // как на новую демонстрацию.
                        if !watch.is_watching_live(&remote_rows) {
                            if let Some(row) = remote_rows.iter().find(|row| row.screen_on) {
                                if watch.choose(Some(row.identity.clone()), &remote_rows) {
                                    switch_watching!();
                                }
                            }
                        }
                        send_participants!();
                    }
                    RoomEvent::ParticipantConnected(participant) => {
                        let identity = participant.identity().to_string();
                        upsert_row(&mut remote_rows, &identity, &participant.name());
                        if let Some(recording) = &mut recording {
                            recording.joined(&identity, &participant.name());
                        }
                        send_participants!();
                    }
                    RoomEvent::ParticipantDisconnected(participant) => {
                        // Свой обрыв SDK показывает как выход всех участников и их повторный
                        // вход: пока переподключаемся сами, такой выход — не уход, и ничего
                        // не делает. Истину восстановит одна сверка при `Reconnected`; запись
                        // возвращается по `TrackSubscribed`, когда SDK возобновит подписку
                        // после рестарта.
                        if !reconnecting {
                            let identity = participant.identity().to_string();
                            // Показывающий вышел: приём сбрасывается, выбор и последний кадр остаются.
                            if watch.identity() == Some(identity.as_str()) {
                                detach_viewing!();
                                // Показывающий вышел: образцы его курсора больше не нужны.
                                cursor.forget(&identity);
                            }
                            remote_rows.retain(|row| row.identity != identity);
                            speaking.remove(&identity);
                            // Пишущий вышел: его индикатор больше не показывают.
                            recorders.stopped(&identity);
                            if let Some(recording) = &mut recording {
                                recording.detach(&identity);
                                recording.left(&identity);
                            }
                            send_participants!();
                            send_recorders!();
                        }
                    }
                    RoomEvent::TrackPublished { publication, participant } => {
                        let active = !publication.is_muted();
                        let identity = participant.identity().to_string();
                        // После полного переподключения публикация может прийти раньше самого участника.
                        upsert_row(&mut remote_rows, &identity, &participant.name());
                        set_microphone_state(&mut remote_rows, &identity, publication.source(), active);
                        note_screen(&mut remote_rows, &identity, &publication);
                        if publication.source() == TrackSource::Screenshare {
                            // Новая публикация — новое поколение курсора: образцы прежнего
                            // показа с их seq не должны блокировать пакеты нового.
                            cursor.forget(&identity);
                            if watch.identity() == Some(identity.as_str()) {
                                // Зритель смотрел этот экран до переподключения или рестарта
                                // показа: подписка возобновляется сразу.
                                publication.set_subscribed(true);
                            } else if !watch.is_watching_live(&remote_rows)
                                && watch.choose(Some(identity.clone()), &remote_rows)
                            {
                                // Автопереключение: пока зритель не смотрит живой показ,
                                // новая демонстрация включается сама.
                                switch_watching!();
                            }
                        }
                        send_participants!();
                    }
                    RoomEvent::TrackUnpublished { publication, participant } => {
                        let identity = participant.identity().to_string();
                        set_microphone_state(&mut remote_rows, &identity, publication.source(), false);
                        if publication.source() == TrackSource::Screenshare {
                            // Показывающий закончил показ: приём сбрасывается, выбор и последний
                            // кадр остаются — рестарт показа возобновит приём по тому же выбору.
                            set_screen_state(&mut remote_rows, &identity, None);
                            if watch.identity() == Some(identity.as_str()) {
                                detach_viewing!();
                            }
                        }
                        if publication.source() == TrackSource::Microphone {
                            if let Some(recording) = &mut recording {
                                recording.detach(&identity);
                            }
                        }
                        send_participants!();
                    }
                    RoomEvent::TrackMuted { publication, participant } => {
                        let identity = participant.identity().to_string();
                        set_microphone_state(&mut remote_rows, &identity, publication.source(), false);
                        // Эхо подтверждает, а не командует: факт заглушки читаем из публикации
                        // (образец — ветвь републикации). Позднее эхо уже снятого мьюта не
                        // двигает флаг, и строка участников не листает «выключен» до `TrackUnmuted`.
                        if identity == local_identity
                            && publication.source() == TrackSource::Microphone
                            && local.get_track_publication(&publication.sid()).is_some_and(|p| p.is_muted())
                        {
                            mic_muted = true;
                            // Эфир кончился и по эху сервера (мьют мог прийти не по кнопке):
                            // запись и уровень показывают то, что уходит в комнату.
                            if let Some(recording) = &mut recording {
                                recording.detach(&local_identity);
                            }
                            sync_level_tap(tract.as_ref(), published.is_some() && !mic_muted, &mut level_tap, &mut level_meter);
                        }
                        send_participants!();
                    }
                    RoomEvent::TrackUnmuted { publication, participant } => {
                        let active = !publication.is_muted();
                        let identity = participant.identity().to_string();
                        set_microphone_state(&mut remote_rows, &identity, publication.source(), active);
                        // Эхо обрабатывается, только если публикация на месте: после её снятия
                        // запоздалое «Unmuted» заново открывало бы тап записи — микрофон
                        // «в эфире» без эфира.
                        if identity == local_identity
                            && publication.source() == TrackSource::Microphone
                            && published.is_some()
                        {
                            mic_muted = false;
                            // Эфир вернулся: запись своего микрофона продолжается тем же
                            // тапом. По кнопке она уже началась в `Unmute` — замена безопасна.
                            if let (Some(recording), Some(tract)) = (&mut recording, &tract) {
                                if let Err(error) = recording.attach_local(tract.add_tap()) {
                                    log::warn!("запись своего микрофона: {error}");
                                }
                            }
                            // Эфир вернулся и по эху сервера: запоздалое «Muted» от заглушенной
                            // публикации могло закрыть тап уровня уже после включения — зеркалим
                            // ветвь `TrackMuted`, иначе индикатор молчит до смены эфира.
                            sync_level_tap(tract.as_ref(), published.is_some() && !mic_muted, &mut level_tap, &mut level_meter);
                        }
                        send_participants!();
                    }
                    RoomEvent::LocalTrackPublished { publication, .. }
                    | RoomEvent::LocalTrackRepublished { publication, .. }
                        if publication.source() == TrackSource::Screenshare => {
                        // После полного переподключения сервер выдаёт публикации новый идентификатор.
                        if let Some(share) = &mut share {
                            share.sid = publication.sid();
                        }
                        // Трек без показа — осиротевший запуск, прервавшийся сразу после публикации:
                        // задача запуска отменена, и снять трек некому.
                        if share.is_none() && share_starting.is_none() {
                            let local = local.clone();
                            let sid = publication.sid();
                            tokio::spawn(async move {
                                if let Err(error) = local.unpublish_track(&sid).await {
                                    log::warn!("осиротевший трек экрана не снят: {error}");
                                }
                            });
                        }
                    }
                    RoomEvent::LocalTrackPublished { publication, .. }
                    | RoomEvent::LocalTrackRepublished { publication, .. }
                        if publication.source() == TrackSource::Microphone => {
                        // Инвариант «публикация ⇒ тракт жив»: сверку и отметку — только
                        // при живом тракте (отметка без тракта роняет сверку тапа).
                        // Тракта нет ⇒ событие осиротевшее: либо тракт ещё у работника
                        // и всё оформит его исход (ветвь успеха `MicOutcome`), либо
                        // захват умер и публикацию снимет аварийная ветвь исхода
                        // («источник прервался во время публикации») — не этот guard.
                        if let Some(tract) = &tract {
                            let sid = publication.sid();
                            // Републикация SDK сохраняет заглушку: сверяем факт с комнатой, чтобы
                            // цикл не считал микрофон включённым после полного переподключения.
                            mic_muted = local.get_track_publication(&sid).is_some_and(|p| p.is_muted());
                            published = Some(sid);
                            // Свой микрофон в запись идёт подпиской на обработанные кадры тракта:
                            // там то, что ушло в эфир. Заглушенный при публикации трек эфир не
                            // получает — чтение начинается, только когда микрофон «в эфире».
                            if !mic_muted
                                && let Some(recording) = &mut recording
                            {
                                if let Err(error) = recording.attach_local(tract.add_tap()) {
                                    log::warn!("запись своего микрофона: {error}");
                                }
                            }
                            // Тап уровня — и здесь: пара «событие SDK / исход работника» может
                            // смениться, а `level_tap_follows` идемпотентен (переоткрывает тап
                            // только при его отсутствии).
                            sync_level_tap(
                                Some(tract),
                                published.is_some() && !mic_muted,
                                &mut level_tap,
                                &mut level_meter,
                            );
                        }
                    }
                    RoomEvent::LocalTrackUnpublished { publication, .. }
                        if publication.source() == TrackSource::Screenshare => {
                        // При полном переподключении SDK сам снимает публикацию и публикует трек заново:
                        // это не конец показа, захват продолжается.
                        if !reconnecting && share.as_ref().is_some_and(|share| share.sid == publication.sid()) {
                            end_share!();
                        }
                    }
                    RoomEvent::LocalTrackUnpublished { publication, .. }
                        if publication.source() == TrackSource::Microphone => {
                        published = None;
                        // Трека больше нет — заглушки тоже: флаг не переживает свою публикацию.
                        mic_muted = false;
                        if let Some(recording) = &mut recording {
                            recording.detach(&local_identity);
                        }
                        // Тап уровня следует за эфиром: при полном переподключении SDK снимает
                        // публикацию сам — без вызова тап оставался бы открытым на мёртвом эфире.
                        sync_level_tap(
                            tract.as_ref(),
                            published.is_some() && !mic_muted,
                            &mut level_tap,
                            &mut level_meter,
                        );
                    }
                    RoomEvent::TrackSubscribed { track, publication, participant, .. } => {
                        let identity = participant.identity().to_string();
                        if publication.source() == TrackSource::Microphone {
                            if let (Some(recording), RemoteTrack::Audio(track)) = (&mut recording, track) {
                                recording.capture(&identity, track.rtc_track());
                            }
                        } else if publication.source() == TrackSource::Screenshare {
                            if watch.identity() == Some(identity.as_str()) {
                                // Приём уже мог стартовать сверкой подписок: повторный запуск
                                // перервал бы идущие кадры.
                                if let (None, RemoteTrack::Video(track)) = (&viewer, track) {
                                    log::info!("экран {} получен: приём стартует", participant.name());
                                    viewer = Some(Viewer::start(track, frame.clone(), screen.clone(), repaint.clone()));
                                }
                            } else if !publication.is_desired() {
                                // Трек пришёл позже просьбы отписаться: подписка на него не действует.
                                publication.set_subscribed(false);
                            }
                        }
                    }
                    RoomEvent::TrackUnsubscribed { publication, participant, .. } => {
                        let identity = participant.identity().to_string();
                        if publication.source() == TrackSource::Microphone {
                            if let Some(recording) = &mut recording {
                                recording.detach(&identity);
                            }
                        } else if publication.source() == TrackSource::Screenshare
                            && watch.identity() == Some(identity.as_str())
                        {
                            log::info!("экран {} снят с приёма", participant.name());
                            detach_viewing!();
                        }
                    }
                    RoomEvent::TrackSubscriptionFailed { participant, track_sid, error } => {
                        // Оформляется только экран, который выбрали: подписку на остальные клиент не заказывает.
                        let screen = participant.get_track_publication(&track_sid);
                        let is_screen = screen.is_some_and(|screen| screen.source() == TrackSource::Screenshare);
                        if is_screen && watch.identity() == Some(participant.identity().as_str()) {
                            let _ = tx.send(UiEvent::ScreenFailed { name: participant.name(), reason: error.to_string() });
                            detach_viewing!();
                        }
                    }
                    // После полного переподключения экран может не опубликоваться снова:
                    // захвата без публикации не оставляем.
                    RoomEvent::Reconnected => {
                        if share.is_some() && !local_shares_screen(&local) {
                            end_share!();
                        }
                        // Синтетические выходы при нашем переподключении ничего не удаляли:
                        // одна сверка со снимком комнаты возвращает списку истину.
                        apply_reconcile!();
                    }
                    RoomEvent::DataReceived { payload, topic, participant: Some(participant), .. } => {
                        let identity = participant.identity().to_string();
                        // Курсор показа: Lossy-пакет, устаревшие отбрасываются по seq.
                        if topic.as_deref() == Some(cursor::TOPIC) {
                            if let Some(sample) = cursor::parse(&payload) {
                                if cursor.update(&identity, sample, Instant::now())
                                    && watch.identity() == Some(identity.as_str())
                                {
                                    repaint.request_repaint_after(CURSOR_REPAINT);
                                }
                            }
                        } else if let Some((signal, name)) =
                            indicator::parse(topic.as_deref(), &payload, &participant.name())
                        {
                            match signal {
                                Signal::Started => recorders.started(&identity, &name),
                                Signal::Stopped => recorders.stopped(&identity),
                            }
                            send_recorders!();
                        }
                    }
                    // Событие несёт тип из протокола; свой тип SDK получается из него через `Into`.
                    RoomEvent::Disconnected { reason } => break disconnected_end(reason.into()),
                    _ => {}
                }
            }
            command = commands.recv() => {
                let Some(command) = command else {
                    break End::Left;
                };
                match command {
                    SessionCommand::Leave => break End::Left,
                    SessionCommand::SetMicrophone(on) => {
                        apply_microphone!(on);
                        sync_level_tap(tract.as_ref(), published.is_some() && !mic_muted, &mut level_tap, &mut level_meter);
                        send_participants!();
                    }
                    SessionCommand::SelectMicrophone(id) => {
                        // Выбор запоминается даже при выключенном микрофоне: включение стартует
                        // тракт на выбранном устройстве. Тот же идентификатор — захват не
                        // перезапускается: комната слала выбор приложения сразу после входа,
                        // устройство тракта уже то же.
                        if mic_busy {
                            // Работник строит или держит тракт: выбор ушёл бы «в никуда» и
                            // молча потерялся — откладывается к вернувшемуся тракту.
                            deferred_mic_device = Some(id);
                        } else if microphone.as_deref() != Some(id.as_str()) {
                            if let Some(tract) = &tract {
                                tract.switch_device(Some(id.clone()));
                            }
                            microphone = Some(id);
                        }
                        // Списки прийдут из фоновой задачи: петля в ADM не встаёт.
                        request_devices!();
                    }
                    SessionCommand::SetEnhancedNoiseSuppression(on) => {
                        // Локальный тумблер помнит выбор сразу: подъём тракта (очередь,
                        // работник) стартует с ним же.
                        enhanced_noise_suppression = on;
                        if mic_busy {
                            deferred_enhanced = Some(on);
                        } else if let Some(tract) = &tract {
                            tract.set_enhanced_noise_suppression(on);
                        }
                    }
                    SessionCommand::SelectOutput(id) => start_output_switch!(id),
                    SessionCommand::StartRecording { parent } => {
                        if recording.is_none() {
                            match Recorder::start(&room, &remote_rows, &parent, &target.server_name, interrupted_tx.clone()) {
                                Ok(recorder) => {
                                    announcer.announce(Signal::Started);
                                    // Момент старта — от него идёт таймер в окне (6.3).
                                    let state =
                                        RecordingState::Active { folder: recorder.folder().to_path_buf(), started_at: Instant::now() };
                                    let _ = tx.send(UiEvent::Recording(state));
                                    let mut recorder = recorder;
                                    // Свой микрофон в запись идёт тапом обработанных кадров
                                    // тракта — там то, что ушло в эфир. Тап ставится, только
                                    // пока микрофон «в эфире» (публикация без заглушки):
                                    // заглушка не роняет источник кадров, и без условия тап
                                    // тянул бы в файл реальный голос при тишине в комнате.
                                    // При выключенном тапа нет — руку эха `TrackUnmuted` и
                                    // исход работника поставят его, когда микрофон станет
                                    // слышен комнате.
                                    if published.is_some()
                                        && !mic_muted
                                        && let Some(tract) = &tract
                                    {
                                        if let Err(error) = recorder.attach_local(tract.add_tap()) {
                                            log::warn!("запись своего микрофона: {error}");
                                        }
                                    }
                                    recording = Some(recorder);
                                }
                                Err(error) => {
                                    log::warn!("запись не началась: {error}");
                                    let _ = tx.send(UiEvent::Notice(format!("Не удалось начать запись: {error}")));
                                }
                            }
                        }
                    }
                    SessionCommand::StopRecording => {
                        if let Some(recorder) = recording.take() {
                            announcer.announce(Signal::Stopped);
                            stop_recording(recorder, &tx).await;
                        }
                    }
                    SessionCommand::ListCaptureSources => {
                        // Перечисление окон может занять время: оно идёт в стороне от цикла сессии.
                        // Захватчик, который не ответил за тайм-аут (WGC-перечисление без
                        // DispatcherQueue может молчать вечно), отвечает отказом, а не вечным
                        // «Собираем список…».
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            let sources = match tokio::time::timeout(SOURCES_TIMEOUT, tokio::task::spawn_blocking(capture::list_sources))
                                .await
                            {
                                Ok(joined) => joined.unwrap_or_else(|error| Err(error.to_string())),
                                Err(_) => Err(SOURCES_TIMEOUT_NOTICE.to_string()),
                            };
                            let _ = tx.send(UiEvent::CaptureSources(sources.clone()));
                            // Миниатюры (OW-7): по одной на источник, в фоне, поток на источник —
                            // COM и одиночный кадр WGC живут на своей нити. Диалог показывает
                            // имена сразу, картинки подставляет по мере готовности.
                            if let Ok(targets) = sources
                                && !targets.is_empty()
                            {
                                tokio::task::spawn_blocking(move || {
                                    std::thread::scope(|scope| {
                                        for target in targets {
                                            let tx = tx.clone();
                                            scope.spawn(move || {
                                                if let Some(image) = capture::capture_thumbnail(&target) {
                                                    let _ = tx.send(UiEvent::CaptureThumbnail {
                                                        kind: target.kind,
                                                        id: target.id,
                                                        image,
                                                    });
                                                }
                                            });
                                        }
                                    });
                                });
                            }
                        });
                    }
                    SessionCommand::StartScreenShare { target } => {
                        if let Some(active) = &share {
                            // Показ уже идёт: окно получает ответ и не остаётся в «запускается».
                            let _ = tx.send(UiEvent::Sharing {
                                state: Sharing::Active(active.label.clone()),
                                generation: share_generation,
                            });
                        } else if share_starting.is_some() {
                            // Запуск уже идёт: новое нажатие его не отменяет и второй не начинает.
                            stop_share_when_started = false;
                            let _ = tx.send(UiEvent::Sharing {
                                state: Sharing::Starting,
                                generation: share_generation,
                            });
                        } else if room.connection_state() != ConnectionState::Connected {
                            // Показ нельзя начать во время переподключения: трек ушёл бы в мёртвую комнату.
                            let _ = tx.send(UiEvent::Sharing { state: Sharing::Idle, generation: share_generation });
                            let _ = tx.send(UiEvent::Notice(format!("Не удалось начать показ экрана: {NOT_CONNECTED}")));
                        } else {
                            // Новый показ — новое поколение: поздние события прежнего показа
                            // (например, Idle от его снятия в стороне) окно отбрасывает.
                            share_generation += 1;
                            stop_share_when_started = false;
                            let local = local.clone();
                            let failed = capture_failed_tx.clone();
                            let started_tx = share_started_tx.clone();
                            let preview = PreviewSink::new(preview.clone(), preview_target.clone(), repaint.clone());
                            share_starting = Some(tokio::spawn(async move {
                                let _ = started_tx.send(ScreenShare::start(&local, target, failed, preview).await);
                            }));
                            let _ = tx.send(UiEvent::Sharing {
                                state: Sharing::Starting,
                                generation: share_generation,
                            });
                        }
                    }
                    SessionCommand::StopScreenShare => {
                        if let Some(started) = share.take() {
                            // Снятие публикации уходит в сторону: цикл событий не ждёт сеть.
                            let lp = room.local_participant();
                            let tx = tx.clone();
                            tokio::spawn(async move { stop_share(&lp, started, share_generation, &tx).await });
                        } else if share_starting.is_some() {
                            // Запуск ещё идёт: когда он закончится, свежий показ сразу остановится.
                            stop_share_when_started = true;
                            let _ = tx.send(UiEvent::Sharing { state: Sharing::Idle, generation: share_generation });
                        }
                    }
                    SessionCommand::Watch(choice) => {
                        if watch.choose(choice, &remote_rows) {
                            switch_watching!();
                        }
                    }
                }
            }
            // Ответ фоновой задачи со списками устройств: окну уходит отчёт, если изменился
            // состав списков или выбор (плановые опросы с тем же результатом молчат).
            lists = devices_rx.recv() => {
                let Some((microphones, outputs, default_microphone, default_output)) = lists else { continue };
                // Дефолт подставляется там, где явного выбора нет: поповер отмечает
                // устройство, с которым де-факто работает звук.
                let microphone = microphone.as_deref().or(default_microphone.as_deref());
                let output = output.as_deref().or(default_output.as_deref());
                devices_pending = false;
                devices_report.send_if_changed(&tx, &(microphones, outputs), microphone, output);
            }
            // Ответ переключения устройства вывода; следом применяется отложенный выбор.
            switched = output_rx.recv() => {
                let Some((id, result)) = switched else { continue };
                output_pending = false;
                match result {
                    Ok(()) => output = Some(id),
                    Err(error) => {
                        log::warn!("устройство вывода: {error}");
                        let _ = tx.send(UiEvent::Notice(format!("Не удалось переключить устройство вывода: {error}")));
                    }
                }
                if let Some(next) = output_queued.take() {
                    start_output_switch!(next);
                }
                request_devices!();
            }
            // Входная публикация: одноразовый приказ уходит работнику на первом проходе
            // цикла — ожиданий до `select!` нет (решение 7.8).
            job = initial_mic_rx.recv() => {
                let Some(job) = job else { continue };
                spawn_mic_job(
                    job,
                    local.clone(),
                    tract_failed_tx.clone(),
                    enhanced_failed_tx.clone(),
                    mic_result_tx.clone(),
                );
            }
            // Исход работника: факт тракта и публикации — циклу, кнопке — факт,
            // очереди приказов — ход.
            outcome = mic_result_rx.recv() => {
                let Some(MicOutcome { on, tract: returned_tract, sid, error }) = outcome else { continue };
                mic_busy = false;
                // Успех без тракта бывает только у пути `Publish`; флаг — до переноса
                // тракта в состояние, иначе значение уже переехало.
                let tract_came_back = returned_tract.is_some();
                if let Some(new_tract) = returned_tract {
                    tract = Some(new_tract);
                }
                if let Some(error) = error {
                    log::warn!("микрофон: {error}");
                    // Глагол — по приказу: работник может не выполнить и входную
                    // публикацию заглушенного трека.
                    let verb = if on { "включить" } else { "выключить" };
                    let _ = tx.send(UiEvent::Notice(format!("Не удалось {verb} микрофон: {error}")));
                    // Подъём тракта (StartAndPublish) не удался — тракта у цикла и не было:
                    // чистить нечего, следующее включение стартует свежий. Путь Publish
                    // живой тракт не трогает: работник публиковал клон его источника,
                    // неудавшаяся переговорка тракт не убивает. Отложенный `SelectMicrophone`
                    // при неудаче не сбрасывается: он применится к следующему удачному
                    // тракту через `switch_device` — пользователь услышит один перезапуск
                    // захвата устройства, так задумано (отложенные записи при отказе живут).
                    send_microphone!();
                    // Форс-откат оптимистичной строки: дифф увидел бы «без изменений»
                    // и не вернул бы её к истине.
                    send_participants!(force);
                } else if !tract_came_back
                    && tract.is_none()
                    && let Some(sid) = sid
                {
                    // Публикация доехала, но её источник — тёплый тракт — умер в полёте
                    // (успех без тракта бывает только у пути `Publish`): в эфире остался
                    // бы мёртвый трек, тишина при «включённой» кнопке. Снимаем публикацию
                    // в стороне и считаем исход отказом: следующее включение стартует заново.
                    let lp = room.local_participant();
                    tokio::spawn(async move {
                        if let Err(e) = lp.unpublish_track(&sid).await {
                            log::warn!("аварийное снятие микрофона: {e}");
                        }
                    });
                    let verb = if on { "включить" } else { "выключить" };
                    let _ = tx.send(UiEvent::Notice(format!(
                        "Не удалось {verb} микрофон: источник микрофона прервался во время публикации"
                    )));
                    // Кнопке — факт «выключено»: живого опубликованного микрофона нет.
                    let _ = tx.send(UiEvent::Microphone { on: false, pending: false });
                    // Форс-откат оптимистичной строки — как в ветке ошибки.
                    send_participants!(force);
                } else if let Some(sid) = sid {
                    // Факт заглушки читаем из публикации: работник ставил её по приказу.
                    mic_muted = local.get_track_publication(&sid).is_some_and(|p| p.is_muted());
                    published = Some(sid);
                    sync_level_tap(tract.as_ref(), published.is_some() && !mic_muted, &mut level_tap, &mut level_meter);
                    // Событие SDK о публикации могло обогнать исход работника: тракта тогда
                    // ещё не было, и запись своего микрофона не началась. Здесь обе части
                    // на месте — запись начинается сразу, не дожидаясь републикации.
                    if !mic_muted
                        && let (Some(recording), Some(tract)) = (&mut recording, &tract)
                    {
                        if let Err(error) = recording.attach_local(tract.add_tap()) {
                            log::warn!("запись своего микрофона: {error}");
                        }
                    }
                    send_microphone!();
                    // Отложенные к вернувшемуся тракту настройки — по одной, «последний выигрывает».
                    if let Some(device) = deferred_mic_device.take()
                        && microphone.as_deref() != Some(device.as_str())
                    {
                        if let Some(new_tract) = &tract {
                            new_tract.switch_device(Some(device.clone()));
                        }
                        microphone = Some(device);
                        // Выбор применился в стороне от команды: перечисление вернёт прежний
                        // состав, и отчёт со сменившимся выбором уйдёт окну сразу, а не с
                        // плановым тиком.
                        request_devices!();
                    }
                    if let Some(enhanced) = deferred_enhanced.take()
                        && let Some(new_tract) = &tract
                    {
                        new_tract.set_enhanced_noise_suppression(enhanced);
                    }
                    send_participants!();
                }
                // Последний приказ, пришедший во время работы, применяется после исхода.
                if let Some(queued) = mic_queued.take() {
                    apply_microphone!(queued);
                }
                // Слив очереди мог передвинуть заглушку (включение при занятом работнике):
                // тап уровня следует за эфиром, как и тап записи, который ставит сама
                // ветвь «Unmute». Без него индикатор молчит до следующей смены эфира.
                sync_level_tap(tract.as_ref(), published.is_some() && !mic_muted, &mut level_tap, &mut level_meter);
                // Строки участников — после слива очереди: слитый Mute/Unmute передвигает
                // заглушку уже после строк исхода; без изменений дифф-макрос — no-op.
                send_participants!();
            }
            error = tract_failed_rx.recv() => {
                let Some(error) = error else {
                    break End::Lost("тракт микрофона прервался без причины".to_string());
                };
                log::warn!("тракт микрофона: {error}");
                // Тракт уже остановлен: публикация без источника кадров — тишина в эфире.
                // Тракт чистим безусловно: во время переподключения публикация могла быть
                // снята SDK раньше смерти тракта. Снятие уходит в сторону — цикл событий
                // не ждёт сеть.
                if let Some(sid) = published.take() {
                    let lp = room.local_participant();
                    tokio::spawn(async move {
                        if let Err(e) = lp.unpublish_track(&sid).await {
                            log::warn!("аварийное снятие микрофона: {e}");
                        }
                    });
                }
                tract = None;
                // Заглушки без публикации не бывает: следующее включение публикует заново.
                mic_muted = false;
                sync_level_tap(tract.as_ref(), published.is_some() && !mic_muted, &mut level_tap, &mut level_meter);
                let _ = tx.send(UiEvent::Notice(format!("Микрофон недоступен: {error}")));
                // Кнопка могла остаться «в процессе» или включённой: тракта нет — выключена.
                send_microphone!();
                send_participants!();
            }
            error = enhanced_failed_rx.recv() => {
                // Тракт продолжает работать на RNNoise; галочка выключается вместе с сообщением.
                // Канал не закрывается: передатчик живёт до конца сессии.
                let Some(error) = error else { continue };
                log::warn!("улучшенное шумоподавление: {error}");
                // DFN упал: локальный тумблер сбрасывается, как в обработчике команды, —
                // иначе включение микрофона в этой же встрече поднимет тракт со старым true.
                enhanced_noise_suppression = false;
                let _ = tx.send(UiEvent::Notice(format!("Улучшенное шумоподавление недоступно: {error}")));
                let _ = tx.send(UiEvent::EnhancedNoiseSuppression(false));
            }
            // Захват остановился сам: показываемый монитор или окно исчезли.
            failed = capture_failed_rx.recv() => {
                // Сообщение могло догнать уже остановленный или заменённый показ: номер показывает, чей поток его прислал.
                let current = failed.filter(|failed| share.as_ref().is_some_and(|share| share.id() == failed.id));
                if current.is_some()
                    && let Some(started) = share.take()
                {
                    let _ = tx.send(UiEvent::Notice(SOURCE_GONE_NOTICE.to_string()));
                    // Снятие уходит в сторону — цикл событий не ждёт сеть.
                    let lp = room.local_participant();
                    let tx = tx.clone();
                    tokio::spawn(async move { stop_share(&lp, started, share_generation, &tx).await });
                }
            }
            // Запуск показа закончился в стороне: трек опубликован или захватчик отказал.
            started = share_started_rx.recv() => {
                share_starting = None;
                match started {
                    // «Прекратить» успело до запуска: свежий показ сразу останавливается.
                    Some(Ok(started)) if stop_share_when_started => {
                        stop_share_when_started = false;
                        // Снятие уходит в сторону — цикл событий не ждёт сеть.
                        let lp = room.local_participant();
                        let tx = tx.clone();
                        tokio::spawn(async move { stop_share(&lp, started, share_generation, &tx).await });
                    }
                    Some(Ok(started)) => {
                        let _ = tx.send(UiEvent::Sharing {
                            state: Sharing::Active(started.label.clone()),
                            generation: share_generation,
                        });
                        share = Some(started);
                    }
                    Some(Err(text)) => {
                        log::warn!("показ экрана не начался: {text}");
                        let _ = tx.send(UiEvent::Sharing { state: Sharing::Idle, generation: share_generation });
                        let _ = tx.send(UiEvent::ShareFailed { reason: text });
                    }
                    None => {}
                }
            }
            // Писатель сам закончил запись: прервал из-за ошибки или упал. Файлы уже закрыты.
            interrupted = interrupted_rx.recv() => {
                // После перезапуска записи может догнать запоздалое сообщение прежнего писателя.
                let stale = match (&interrupted, &recording) {
                    (Some(interrupted), Some(recorder)) => {
                        !interruption_is_current(&interrupted.folder, Some(recorder.folder()))
                    }
                    _ => false,
                };
                if stale {
                    let folder = interrupted.map_or_else(String::new, |event| event.folder.display().to_string());
                    log::warn!("запись в {folder} прервана уже после перезапуска: сообщение устарело");
                    continue;
                }
                let active = recording.take();
                let (reason, folder) = if let Some(interrupted) = interrupted { (interrupted.reason, interrupted.folder) } else {
                    log::error!("писатель записи остановился без сообщения");
                    (
                        InterruptReason::WriteError,
                        active.map_or_else(PathBuf::new, |recorder| recorder.folder().to_path_buf()),
                    )
                };
                announcer.announce(Signal::Stopped);
                let _ = tx.send(UiEvent::Recording(RecordingState::Finished(folder.clone())));
                let _ = tx.send(UiEvent::Notice(interruption_notice(reason, &folder)));
            }
            _ = devices_tick.tick() => {
                request_devices!();
                // Экраны выравниваются: потерянная подписка на показ запрашивается вновь.
                sync_screens!();
                // Сторож застоя кадров: подписка держится, поэтому пауза — это сеть или
                // сервер; приём восстанавливается ICE и повтором ключевого кадра, развороты
                // подписки сами по себе приём не возвращают. Предупреждение — раз за эпизод.
                let idle = frame.idle();
                let stalled = frames_stalled(idle, watch.is_watching_live(&remote_rows), WATCH_STALL);
                if stalled && !stall_logged {
                    log::warn!("кадры экрана не идут более {} с: приём должен восстановиться сам", WATCH_STALL.as_secs());
                    stall_logged = true;
                } else if !stalled {
                    stall_logged = false;
                }
            }
            // Сверка списка с комнатой: расхождения, до которых события не дошли,
            // разгоняются сами. Во время своего переподключения сверка не делается:
            // SDK вывел всех участников, и снимок был бы пустым.
            _ = reconcile_tick.tick() => {
                if !reconnecting {
                    apply_reconcile!();
                }
            }
            // Показывающий не вернулся за отведённое время после переподключения.
            () = tokio::time::sleep_until(choice_check_at.unwrap_or_else(tokio::time::Instant::now)), if choice_check_at.is_some() => {
                choice_check_at = None;
                if watch.reconnected(&remote_rows) {
                    stop_viewing!();
                }
            }
            // Повтор сообщает о записи тем, кто вошёл позже или переподключился.
            _ = announce_tick.tick() => {
                if recording.is_some() {
                    announcer.announce(Signal::Started);
                }
            }
            // Журнал входящего звука: статистику не достали (ошибка, тайм-аут) — строка
            // просто не пишется, встрече это не мешает.
            _ = sound_tick.tick() => {
                sound_journal.log(&room).await;
            }
            // Уровень своего микрофона: окно показывает его в поповере устройств.
            _ = level_tick.tick() => {
                let level = drain_level(level_tap.as_ref(), &mut level_meter);
                #[expect(
                    clippy::float_cmp,
                    reason = "уровень каждый тик считается одним и тем же детерминированным путём: точное равенство и означает «не изменился»"
                )]
                if level != level_sent {
                    level_sent = level;
                    let _ = tx.send(UiEvent::MicLevel(level));
                }
            }
        }
    };

    // Запись закрывается до выхода из комнаты: участники успевают получить «запись остановлена».
    let mut notice = match end {
        End::Left => String::new(),
        End::Lost(notice) => notice,
    };
    if let Some(recorder) = recording.take() {
        announcer.announce(Signal::Stopped);
        let folder = recorder.folder().to_path_buf();
        let stopped = tokio::time::timeout(RECORD_STOP_TIMEOUT, recorder.stop()).await;
        match stopped {
            Ok(Ok(())) => {
                // Запись закрылась до выхода: тост уходит раньше `Left`, когда окно ещё в комнате,
                // но рисуется уже в лобби — отступ тостов выбирается при отрисовке по `in_room()` (решение 23).
                let _ = tx.send(UiEvent::NoticeFolder {
                    text: recording_stopped_notice(&folder),
                    folder,
                });
            }
            Ok(Err(error)) => {
                log::warn!("запись: {error}");
                if notice.is_empty() {
                    notice = format!("Запись остановлена с ошибкой: {error}");
                }
            }
            Err(_) => {
                // Писатель не закрыл файлы за отведённое время: бросаем Recorder — его Drop
                // снимает чтение дорожек, писатель закрывает файлы, когда канал опустеет.
                log::warn!(
                    "запись не закрылась за {} с: файлы закроет Drop писателя",
                    RECORD_STOP_TIMEOUT.as_secs()
                );
            }
        }
    }
    // Показ экрана снимается до выхода из комнаты; захват останавливается вместе с показом.
    if let Some(share) = share.take() {
        let lp = room.local_participant();
        match tokio::time::timeout(SHARE_STOP_TIMEOUT, share.stop(&lp)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => log::debug!("показ экрана не снят при выходе: {error}"),
            Err(_) => {
                // Не снялся за отведённое время: бросаем — Drop захвата останавливает поток.
                log::warn!(
                    "показ экрана не снялся за {} с: захват бросается",
                    SHARE_STOP_TIMEOUT.as_secs()
                );
            }
        }
    }
    // Идущий запуск показа останавливается; осиротевший после публикации трек снимается
    // обработчиком события о публикации.
    if let Some(starting) = share_starting.take() {
        starting.abort();
    }
    drop(viewer.take());
    frame.clear();
    screen.set(None);
    announcer.finish(ANNOUNCE_FLUSH).await;
    if tokio::time::timeout(CLOSE_TIMEOUT, room.close()).await.is_err() {
        // Зависший teardown иначе держит соединение открытым вечно: сервер продолжал бы
        // числить участника в комнате «призраком» (инцидент 2026-11-27). Бросаем: при
        // выходе из приложения сигнал оборвётся, и сервер увидит обрыв связи.
        log::warn!(
            "комната не закрылась за {} с: соединение бросается",
            CLOSE_TIMEOUT.as_secs()
        );
    }
    let _ = tx.send(UiEvent::Left { notice, session });
    Ok(())
}

/// Снимок присутствующих по комнате: с ним список окна сверяется на тике и при
/// `Reconnected`. «Микрофон включён» — публикация микрофона не заглушена; экран —
/// есть публикация показа, и кодек читается из неё же.
///
/// `remote_participants()` — `HashMap`: порядок обхода не задан, и новые ряды
/// `remote_rows` приходят в непредсказуемом порядке. Ничто не вправе полагаться
/// на порядок строк: окно сортирует список само (`participants_list`).
fn snapshot_present(room: &Room) -> Vec<ParticipantSnapshot> {
    room.remote_participants()
        .into_values()
        .map(|participant| {
            let mut microphone_on = false;
            let mut screen_on = false;
            let mut screen_codec = None;
            for publication in participant.track_publications().into_values() {
                match publication.source() {
                    TrackSource::Microphone => microphone_on = !publication.is_muted(),
                    TrackSource::Screenshare => {
                        screen_on = true;
                        let mime = publication.mime_type();
                        screen_codec = Some(codec_name(&mime).to_string());
                    }
                    _ => {}
                }
            }
            ParticipantSnapshot {
                identity: participant.identity().to_string(),
                name: participant.name(),
                microphone_on,
                screen_on,
                screen_codec,
            }
        })
        .collect()
}

/// Чем закончилась встреча.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum End {
    /// Участник вышел сам.
    Left,
    /// Встреча кончилась не выходом участника: обрыв связи, вытеснение другим входом
    /// с того же места; в значении — сообщение для окна.
    Lost(String),
}

pub(crate) fn disconnected_end(reason: DisconnectReason) -> End {
    match reason {
        DisconnectReason::ClientInitiated => return End::Left,
        // Вытеснение: тот же человек вошёл в комнату с другого места (Р13) —
        // не обрыв связи, и причина называется прямо.
        DisconnectReason::DuplicateIdentity => return End::Lost(DUPLICATE_IDENTITY_NOTICE.to_string()),
        _ => {}
    }
    // Всё остальное — не по воле участника: обрыв сети, закрытие или удаление комнаты LiveKit,
    // например после перезапуска сервера. Комната kiotalk вечная, для участника это один обрыв.
    log::warn!("отключён от комнаты: {reason:?}");
    End::Lost(CONNECTION_LOST.to_string())
}

fn connection_state_text(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connected => CONNECTION_CONNECTED,
        ConnectionState::Reconnecting => "Переподключение…",
        ConnectionState::Disconnected => "Отключено",
    }
}

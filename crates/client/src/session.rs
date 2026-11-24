use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Context;
use kiotalk_core::invite::{parse, service_base};
use kiotalk_core::recording::InterruptReason;
use livekit::e2ee::{
    E2eeOptions, EncryptionType,
    key_provider::{KeyProvider, KeyProviderOptions},
};
use livekit::prelude::*;
use tokio::sync::mpsc;

use crate::{
    api,
    recording_indicator::{self, Recorders, Signal},
    recorder::Recorder,
    screen_capture::{self, CaptureTarget, NOT_CONNECTED, ScreenShare},
    screen_view::{LatestFrame, Viewer, Watch},
};

/// Так часто обновляется список устройств: так подхватываются наушники, подключённые во встрече.
const DEVICES_REFRESH: Duration = Duration::from_secs(2);
/// Пока идёт запись, сообщение о ней повторяется так часто: его получают вошедшие позже
/// и переподключившиеся участники.
const ANNOUNCE: Duration = Duration::from_secs(5);
/// Столько выход из встречи ждёт отправки последних сообщений о записи.
const ANNOUNCE_FLUSH: Duration = Duration::from_secs(1);
/// Столько после переподключения ждут возвращения показывающего, прежде чем сбросить выбор
/// в «Смотрю»: участники приходят не сразу и не в одном порядке с событием о связи.
const CHOICE_GRACE: Duration = Duration::from_secs(3);
/// Столько зритель живого показа ждёт кадры, прежде чем развернуть подписку заново:
/// подписка может числиться установленной (`is_desired` и `track()` при этом врут),
/// а приёма не быть — после обрыва ICE сам по себе он не восстанавливается.
const WATCH_STALL: Duration = Duration::from_secs(10);
/// Отступ между развёртками подписки: при мёртвом потоке сторож не молотит по кругу.
const RESUBSCRIBE_COOLDOWN: Duration = Duration::from_secs(15);
/// Подписочные сообщения SDK шлёт из отдельных задач, поэтому два встречных запроса подряд
/// доходят до сервера в произвольном порядке и побеждает последний (шаг 5: так терялся выбор;
/// 2026-11-24: так сторож сам рвал подписку true/false в одном тике). Развороты разводим по
/// тикам: не чаще одного сигнала за этот интервал.
const SUBSCRIPTION_SPACING: Duration = Duration::from_secs(1);

/// Так SDK 0.12 показывает отказ сервера на рукопожатии. Сервер LiveKit отвечает 500, когда комната
/// заполнена, и причину не передаёт (`ErrMaxParticipantsExceeded`, `pkg/rtc/errors.go` сервера).
const ROOM_FULL_MARKER: &str = "handshake error: 500";
const ROOM_FULL_TEXT: &str = "Встреча заполнена: максимум 10 участников";
const CONNECTION_LOST: &str = "Соединение с встречей потеряно";
const ROOM_FINISHED: &str = "Встреча завершена";
const MICROPHONE_UNAVAILABLE: &str = "Микрофон недоступен: вы вошли без микрофона";

/// Состояние соединения, которое окно показывает сразу после входа.
pub(crate) const CONNECTION_CONNECTED: &str = "Подключено";

pub struct JoinParams {
    pub url: String,
    pub token: String,
    pub key: Vec<u8>,
}

/// Как сессия говорит с окном.
pub struct SessionSink {
    pub events: mpsc::UnboundedSender<UiEvent>,
    /// Просит окно перерисоваться, когда пришёл кадр экрана: само оно перерисовывается раз в 200 мс.
    pub repaint: egui::Context,
    /// Последний кадр показываемого экрана; окно забирает его при отрисовке.
    pub frame: Arc<LatestFrame>,
}

/// Команда сессии. Окно отправляет её после `UiEvent::Connected`.
#[derive(Debug)]
pub enum SessionCommand {
    /// Включает или выключает микрофон: публикация трека ставится или снимается.
    SetMicrophone(bool),
    /// Переключает микрофон на устройство с таким `Device::id` из `UiEvent::Devices`.
    SelectMicrophone(String),
    /// Переключает устройство вывода.
    SelectOutput(String),
    /// Начинает запись встречи в новую папку внутри `parent`.
    StartRecording { parent: PathBuf },
    /// Заканчивает запись.
    StopRecording,
    /// Перечисляет мониторы и окна, которые можно показать; список придёт с `UiEvent::CaptureSources`.
    ListCaptureSources,
    /// Начинает показ монитора или окна.
    StartScreenShare { target: CaptureTarget },
    /// Заканчивает показ экрана.
    StopScreenShare,
    /// Выбор в «Смотрю»: чей экран смотреть; `None` — «Ничего».
    Watch(Option<String>),
    /// Выходит из встречи; идущая запись закрывается до выхода.
    Leave,
}

/// Запись на этом компьютере — то, что показывает окно встречи.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordingState {
    /// Записи нет.
    Idle,
    /// Идёт запись; в значении — папка с файлами.
    Active(PathBuf),
    /// Запись закончилась; в значении — папка с готовыми файлами.
    Finished(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Идентификатор устройства, стабильный при переподключении.
    pub id: String,
    pub name: String,
}

/// Показ своего экрана — то, что показывает окно встречи.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sharing {
    /// Показа нет.
    Idle,
    /// Показ запускается: захват ещё не опубликован.
    Starting,
    /// Идёт показ; в значении — «Монитор 1» или заголовок окна.
    Active(String),
}

/// Строка списка участников. Первая строка — сам участник.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParticipantRow {
    pub identity: String,
    pub name: String,
    pub is_self: bool,
    pub speaking: bool,
    pub microphone_on: bool,
    /// Показывает ли участник экран; `screen_codec` — каким кодеком он закодирован (пусто, если не показывает).
    pub screen_on: bool,
    pub screen_codec: String,
}

#[derive(Debug)]
pub enum UiEvent {
    Connected { room: String },
    ConnectionChanged(String),
    /// Весь список участников: окно заменяет свой целиком.
    Participants(Vec<ParticipantRow>),
    /// Устройства и идентификаторы выбранных; `None` — системное устройство по умолчанию.
    Devices {
        microphones: Vec<Device>,
        outputs: Vec<Device>,
        microphone: Option<String>,
        output: Option<String>,
    },
    Recording(RecordingState),
    /// Кто из остальных участников пишет встречу, в порядке появления.
    Recorders(Vec<String>),
    /// Мониторы и окна, которые можно показать; ошибка — если захват недоступен.
    CaptureSources(Result<Vec<CaptureTarget>, String>),
    Sharing(Sharing),
    /// Чей экран смотрят в «Смотрю»; `None` — «Ничего».
    Watching(Option<String>),
    /// Сообщение во встрече, не мешающее её продолжать: микрофон недоступен, устройство не переключилось.
    Notice(String),
    /// Встреча закончилась: участник вышел сам (`notice` пуста) или соединение оборвалось.
    Left { notice: String },
    /// Войти не удалось. При `retryable` окно показывает кнопку «Повторить».
    Failed { text: String, retryable: bool },
}

/// Разбирает ссылку, получает токен у сервиса и проводит встречу. Всё в одной tokio-задаче.
pub fn spawn_by_link(
    link: String,
    name: String,
    microphone_on: bool,
    sink: SessionSink,
    commands: mpsc::UnboundedReceiver<SessionCommand>,
    rt: &tokio::runtime::Handle,
) -> tokio::task::JoinHandle<()> {
    rt.spawn(async move {
        let SessionSink { events, repaint, frame } = sink;
        let tx = events.clone();
        let failed = |text: String, retryable: bool| {
            let _ = tx.send(UiEvent::Failed { text, retryable });
        };

        let invite = match parse(&link) {
            Ok(invite) => invite,
            Err(error) => return failed(format!("Некорректная ссылка: {error}"), false),
        };
        let Some(service_base) = service_base(link.trim()) else {
            return failed("Некорректная ссылка: это не адрес сервиса".to_string(), false);
        };
        let key = match invite.key() {
            Ok(key) => key,
            Err(error) => return failed(format!("Некорректная ссылка: {error}"), false),
        };

        let request =
            tokio::task::spawn_blocking(move || api::fetch_token(&service_base, &invite, &name));
        let fetched = match request.await {
            Ok(Ok(fetched)) => fetched,
            Ok(Err(error)) => return failed(error.text(), error.retryable()),
            Err(error) => return failed(format!("Сервер недоступен: {error}"), true),
        };

        let params = JoinParams { url: fetched.url, token: fetched.token, key: key.to_vec() };
        let sink = SessionSink { events, repaint, frame };
        if let Err(error) = run(params, microphone_on, sink, commands).await {
            let (text, retryable) = join_failure(&format!("{error:#}"));
            failed(text, retryable);
        }
    })
}

/// Подключается к комнате и обслуживает встречу, пока не случится `End`.
async fn run(
    params: JoinParams,
    microphone_on: bool,
    sink: SessionSink,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) -> anyhow::Result<()> {
    let SessionSink { events: tx, repaint, frame } = sink;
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
    options.encryption = Some(E2eeOptions { encryption_type: EncryptionType::Gcm, key_provider });
    let (room, mut events) = Room::connect(&params.url, &params.token, options)
        .await
        .context("не удалось подключиться к серверу")?;
    room.e2ee_manager().set_enabled(true);

    // PlatformAudio держим до конца сессии: при уничтожении отключается аудиоподсистема.
    // Без неё встреча продолжается, но без микрофона.
    // Сообщения о старте копятся и уходят окну после `Connected`: пока встреча не открылась,
    // окно их не показывает.
    let mut notices: Vec<String> = Vec::new();
    let audio = match PlatformAudio::new() {
        Ok(audio) => Some(audio),
        Err(error) => {
            log::warn!("аудиоустройства недоступны: {error}");
            notices.push(MICROPHONE_UNAVAILABLE.to_string());
            None
        }
    };

    // Идентификатор публикации трека микрофона: нет публикации — микрофон выключен.
    // Публикуется только включённый микрофон: иначе вход делал две лишние переговорки —
    // публикацию с немедленным снятием, на которых ломался ранний показ экрана.
    let mut published: Option<TrackSid> = None;
    if publishes_microphone_at_join(audio.is_some(), microphone_on) {
        if let Err(error) = set_microphone(&room, audio.as_ref(), &mut published, true).await {
            log::warn!("микрофон: {error}");
            notices.push(format!("Не удалось включить микрофон: {error}"));
        }
    }

    let _ = tx.send(UiEvent::Connected { room: room.name() });
    for notice in notices {
        let _ = tx.send(UiEvent::Notice(notice));
    }

    let local = room.local_participant();
    let local_identity = local.identity().to_string();
    let local_name = local.name();
    let mut speaking: HashSet<String> = HashSet::new();
    let mut remote_rows: Vec<ParticipantRow> = Vec::new();
    let mut microphone: Option<String> = None;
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
    // «Прекратить», нажатое во время запуска: свежий показ останавливается, как только запустится.
    let mut stop_share_when_started = false;
    let mut viewer: Option<Viewer> = None;
    let mut watch = Watch::default();
    // Момент, когда выбор в «Смотрю» сбросится, если показывающий не вернётся после переподключения.
    let mut choice_check_at: Option<tokio::time::Instant> = None;
    // Сторож застоя кадров: развёртка подписки идёт по кругу через тик — false, затем true.
    let mut resubscribe_next_tick = false;
    let mut resubscribed_at: Option<tokio::time::Instant> = None;
    // Момент последнего сигнала о подписке: встречные развороты разводятся по тикам.
    let mut last_sub_signal: Option<Instant> = None;
    // Поток захвата сообщает сюда, когда показываемый монитор или окно исчезли.
    let (capture_failed_tx, mut capture_failed_rx) = mpsc::unbounded_channel();
    // Передатчик живёт, пока работает сессия: приёмник не закрывается, когда записи нет.
    let (interrupted_tx, mut interrupted_rx) = mpsc::unbounded_channel();
    let announcer = Announcer::start(&room);

    let mut devices_tick =
        tokio::time::interval_at(tokio::time::Instant::now() + DEVICES_REFRESH, DEVICES_REFRESH);
    let mut announce_tick = tokio::time::interval(ANNOUNCE);
    let mut devices_now = device_lists(audio.as_ref());
    let _ = tx.send(devices_event(&devices_now, microphone.as_deref(), output.as_deref()));

    macro_rules! send_participants {
        () => {
            let _ = tx.send(participants_event(
                &local_identity,
                &local_name,
                published.is_some(),
                &speaking,
                &remote_rows,
            ));
        };
    }
    macro_rules! send_recorders {
        () => {
            let _ = tx.send(UiEvent::Recorders(recorders.names()));
        };
    }
    // Задача приёма стартует, как только у выбранного экрана есть трек: событие о подписке
    // могло прийти раньше выбора, и тогда второго события не будет.
    macro_rules! sync_screens {
        () => {
            if let Some(track) = sync_subscriptions(&room, &watch, &mut last_sub_signal) {
                if viewer.is_none() {
                    viewer = Some(Viewer::start(track, frame.clone(), repaint.clone()));
                }
            }
        };
    }
    macro_rules! stop_viewing {
        () => {
            drop(viewer.take());
            frame.clear();
            let _ = tx.send(UiEvent::Watching(watch.identity().map(str::to_string)));
        };
    }
    // Приём чужого экрана сбрасывается, но выбор и последний кадр остаются: показ того же
    // показывающего может вернуться, а до смены выбора кадр стоит в области по спецификации.
    macro_rules! detach_viewing {
        () => {
            drop(viewer.take());
        };
    }
    // Смена выбора: кадр прежнего экрана не должен остаться на месте нового.
    macro_rules! switch_watching {
        () => {
            drop(viewer.take());
            frame.clear();
            sync_screens!();
            let _ = tx.send(UiEvent::Watching(watch.identity().map(str::to_string)));
        };
    }
    macro_rules! end_share {
        () => {
            share = None;
            let _ = tx.send(UiEvent::Sharing(Sharing::Idle));
        };
    }

    let end = loop {
        tokio::select! {
            event = events.recv() => {
                let event = match event {
                    Some(event) => event,
                    None => break End::Lost(CONNECTION_LOST.to_string()),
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
                        let identity = participant.identity().to_string();
                        // Показывающий вышел: приём сбрасывается, выбор и последний кадр остаются.
                        if watch.identity() == Some(identity.as_str()) {
                            detach_viewing!();
                        }
                        remote_rows.retain(|row| row.identity != identity);
                        speaking.remove(&identity);
                        // Пишущий вышел: его индикатор больше не показывают.
                        recorders.stopped(&identity);
                        if let Some(recording) = &mut recording {
                            recording.detach(&identity);
                            // Пока переподключаемся сами, остальные на самом деле в комнате:
                            // их файлы продолжаются, а пауза в них — тишина.
                            if !reconnecting {
                                recording.left(&identity);
                            }
                        }
                        send_participants!();
                        send_recorders!();
                    }
                    RoomEvent::TrackPublished { publication, participant } => {
                        let active = !publication.is_muted();
                        let identity = participant.identity().to_string();
                        // После полного переподключения публикация может прийти раньше самого участника.
                        upsert_row(&mut remote_rows, &identity, &participant.name());
                        set_microphone_state(&mut remote_rows, &identity, publication.source(), active);
                        note_screen(&mut remote_rows, &identity, &publication);
                        if publication.source() == TrackSource::Screenshare {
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
                        send_participants!();
                    }
                    RoomEvent::TrackUnmuted { publication, participant } => {
                        let active = !publication.is_muted();
                        let identity = participant.identity().to_string();
                        set_microphone_state(&mut remote_rows, &identity, publication.source(), active);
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
                        published = Some(publication.sid());
                        // Свой микрофон в запись идёт параллельным захватом: трек SDK кадры
                        // в sink не отдаёт (`self_capture.rs`). Чтение живёт, пока трек
                        // опубликован; устройство — выбранное или системное по умолчанию.
                        if let Some(recording) = &mut recording {
                            if let Err(error) = recording.attach_local(microphone.as_deref().map(str::to_string)) {
                                log::warn!("запись своего микрофона: {error}");
                            }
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
                        if let Some(recording) = &mut recording {
                            recording.detach(&local_identity);
                        }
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
                                    viewer = Some(Viewer::start(track, frame.clone(), repaint.clone()));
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
                            let _ = tx.send(UiEvent::Notice(format!(
                                "Не удалось показать экран {}: {error}",
                                participant.name()
                            )));
                            detach_viewing!();
                        }
                    }
                    // После полного переподключения экран может не опубликоваться снова:
                    // захвата без публикации не оставляем.
                    RoomEvent::Reconnected => {
                        if share.is_some() && !local_shares_screen(&local) {
                            end_share!();
                        }
                    }
                    RoomEvent::DataReceived { payload, topic, participant: Some(participant), .. } => {
                        if let Some((signal, name)) =
                            recording_indicator::parse(topic.as_deref(), &payload, &participant.name())
                        {
                            let identity = participant.identity().to_string();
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
                let command = match command {
                    Some(command) => command,
                    None => break End::Left,
                };
                match command {
                    SessionCommand::Leave => break End::Left,
                    SessionCommand::SetMicrophone(on) => {
                        // Включение во время переподключения публикует трек в мёртвую комнату:
                        // после восстановления связи микрофон остаётся выключенным.
                        if on && published.is_none() && room.connection_state() != ConnectionState::Connected {
                            let _ = tx.send(UiEvent::Notice("Не удалось включить микрофон: соединение восстанавливается".to_string()));
                        } else if let Err(error) = set_microphone(&room, audio.as_ref(), &mut published, on).await {
                            log::warn!("микрофон: {error}");
                            let verb = if on { "включить" } else { "выключить" };
                            let _ = tx.send(UiEvent::Notice(format!("Не удалось {verb} микрофон: {error}")));
                        }
                        send_participants!();
                    }
                    SessionCommand::SelectMicrophone(id) => {
                        let result = match &audio {
                            None => Err(MICROPHONE_UNAVAILABLE.to_string()),
                            Some(audio) => audio
                                .switch_recording_device(&RecordingDeviceId::from_unchecked_guid(&id))
                                .map_err(|error| error.to_string()),
                        };
                        match result {
                            Ok(()) => {
                                microphone = Some(id.clone());
                                // Идущая запись своего микрофона переключается вместе с трактом.
                                if published.is_some() {
                                    if let Some(recording) = &mut recording {
                                        if let Err(error) = recording.attach_local(Some(id)) {
                                            log::warn!("запись своего микрофона: {error}");
                                        }
                                    }
                                }
                            }
                            Err(error) => {
                                log::warn!("микрофон: {error}");
                                let _ = tx.send(UiEvent::Notice(format!("Не удалось переключить микрофон: {error}")));
                            }
                        }
                        // Устройство могло исчезнуть: список и выбор пересчитываются здесь же.
                        devices_now = device_lists(audio.as_ref());
                        let _ = tx.send(devices_event(&devices_now, microphone.as_deref(), output.as_deref()));
                    }
                    SessionCommand::SelectOutput(id) => {
                        let result = match &audio {
                            None => Err(MICROPHONE_UNAVAILABLE.to_string()),
                            Some(audio) => audio
                                .switch_playout_device(&PlayoutDeviceId::from_unchecked_guid(&id))
                                .map_err(|error| error.to_string()),
                        };
                        match result {
                            Ok(()) => output = Some(id),
                            Err(error) => {
                                log::warn!("устройство вывода: {error}");
                                let _ = tx.send(UiEvent::Notice(format!("Не удалось переключить устройство вывода: {error}")));
                            }
                        }
                        devices_now = device_lists(audio.as_ref());
                        let _ = tx.send(devices_event(&devices_now, microphone.as_deref(), output.as_deref()));
                    }
                    SessionCommand::StartRecording { parent } => {
                        if recording.is_none() {
                            match Recorder::start(&room, &remote_rows, &parent, interrupted_tx.clone()) {
                                Ok(recorder) => {
                                    announcer.announce(Signal::Started);
                                    let state = RecordingState::Active(recorder.folder().to_path_buf());
                                    let _ = tx.send(UiEvent::Recording(state));
                                    let mut recorder = recorder;
                                    if published.is_some() {
                                        if let Err(error) = recorder.attach_local(microphone.as_deref().map(str::to_string)) {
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
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            let sources = tokio::task::spawn_blocking(screen_capture::list_sources)
                                .await
                                .unwrap_or_else(|error| Err(error.to_string()));
                            let _ = tx.send(UiEvent::CaptureSources(sources));
                        });
                    }
                    SessionCommand::StartScreenShare { target } => {
                        if let Some(active) = &share {
                            // Показ уже идёт: окно получает ответ и не остаётся в «запускается».
                            let _ = tx.send(UiEvent::Sharing(Sharing::Active(active.label.clone())));
                        } else if share_starting.is_some() {
                            // Запуск уже идёт: новое нажатие его не отменяет и второй не начинает.
                            stop_share_when_started = false;
                            let _ = tx.send(UiEvent::Sharing(Sharing::Starting));
                        } else if room.connection_state() != ConnectionState::Connected {
                            // Показ нельзя начать во время переподключения: трек ушёл бы в мёртвую комнату.
                            let _ = tx.send(UiEvent::Sharing(Sharing::Idle));
                            let _ = tx.send(UiEvent::Notice(format!("Не удалось начать показ экрана: {NOT_CONNECTED}")));
                        } else {
                            stop_share_when_started = false;
                            let local = local.clone();
                            let failed = capture_failed_tx.clone();
                            let started_tx = share_started_tx.clone();
                            share_starting = Some(tokio::spawn(async move {
                                let _ = started_tx.send(ScreenShare::start(&local, target, failed).await);
                            }));
                            let _ = tx.send(UiEvent::Sharing(Sharing::Starting));
                        }
                    }
                    SessionCommand::StopScreenShare => {
                        if let Some(started) = share.take() {
                            stop_share(&room, started, &tx).await;
                        } else if share_starting.is_some() {
                            // Запуск ещё идёт: когда он закончится, свежий показ сразу остановится.
                            stop_share_when_started = true;
                            let _ = tx.send(UiEvent::Sharing(Sharing::Idle));
                        }
                    }
                    SessionCommand::Watch(choice) => {
                        if watch.choose(choice, &remote_rows) {
                            switch_watching!();
                        }
                    }
                }
            }
            // Захват остановился сам: показываемый монитор или окно исчезли.
            failed = capture_failed_rx.recv() => {
                // Сообщение могло догнать уже остановленный или заменённый показ: номер показывает, чей поток его прислал.
                let current = failed.filter(|failed| share.as_ref().is_some_and(|share| share.id() == failed.id));
                if let Some(failed) = current {
                    if let Some(started) = share.take() {
                        stop_share(&room, started, &tx).await;
                        let _ = tx.send(UiEvent::Notice(format!("Показ экрана остановлен: {}", failed.reason)));
                    }
                }
            }
            // Запуск показа закончился в стороне: трек опубликован или захватчик отказал.
            started = share_started_rx.recv() => {
                share_starting = None;
                match started {
                    // «Прекратить» успело до запуска: свежий показ сразу останавливается.
                    Some(Ok(started)) if stop_share_when_started => {
                        stop_share_when_started = false;
                        stop_share(&room, started, &tx).await;
                    }
                    Some(Ok(started)) => {
                        let _ = tx.send(UiEvent::Sharing(Sharing::Active(started.label.clone())));
                        share = Some(started);
                    }
                    Some(Err(text)) => {
                        log::warn!("показ экрана не начался: {text}");
                        let _ = tx.send(UiEvent::Sharing(Sharing::Idle));
                        let _ = tx.send(UiEvent::Notice(format!("Не удалось начать показ экрана: {text}")));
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
                let (reason, folder) = match interrupted {
                    Some(interrupted) => (interrupted.reason, interrupted.folder),
                    None => {
                        log::error!("писатель записи остановился без сообщения");
                        (
                            InterruptReason::WriteError,
                            active.map_or_else(PathBuf::new, |recorder| recorder.folder().to_path_buf()),
                        )
                    }
                };
                announcer.announce(Signal::Stopped);
                let _ = tx.send(UiEvent::Recording(RecordingState::Finished(folder.clone())));
                let _ = tx.send(UiEvent::Notice(interruption_notice(reason, &folder)));
            }
            _ = devices_tick.tick() => {
                let lists = device_lists(audio.as_ref());
                if lists != devices_now {
                    devices_now = lists;
                    let _ = tx.send(devices_event(&devices_now, microphone.as_deref(), output.as_deref()));
                }
                // Сторож застоя идёт ПЕРВЫМ: его false не должен встретиться с true сверки
                // в одном тике — встречные подписочные сообщения приходят к серверу в
                // произвольном порядке, побеждает последнее (оно и закрывало даунстрим).
                if resubscribe_next_tick {
                    resubscribe_next_tick = false;
                    if let Some(publication) = watched_publication(&room, watch.identity()) {
                        log::warn!("кадры экрана не шли более {} с: подписка разворачивается заново", WATCH_STALL.as_secs());
                        publication.set_subscribed(true);
                        last_sub_signal = Some(Instant::now());
                    }
                    resubscribed_at = Some(tokio::time::Instant::now());
                    // Сверка безвредна: подписка только что включена, SDK больше не пошлёт.
                    sync_screens!();
                } else {
                    let idle = frame.idle();
                    let since = resubscribed_at.map(|at| at.elapsed());
                    if watch_is_stalled(idle, watch.is_watching_live(&remote_rows), since, WATCH_STALL, RESUBSCRIBE_COOLDOWN) {
                        if let Some(publication) = watched_publication(&room, watch.identity()) {
                            log::warn!("кадры экрана не идут более {} с: снимаю подписку, чтобы развернуть её заново", WATCH_STALL.as_secs());
                            publication.set_subscribed(false);
                            last_sub_signal = Some(Instant::now());
                            resubscribe_next_tick = true;
                            // Сверку в этом тике не зовём: true сверки не должен погнаться за false.
                        }
                    } else {
                        // Экраны выравниваются с выбором: чужие отписываются, потерянный
                        // запрос о выбранном повторяется, приём стартует, когда трек получен.
                        sync_screens!();
                    }
                }
            }
            // Показывающий не вернулся за отведённое время после переподключения.
            _ = tokio::time::sleep_until(choice_check_at.unwrap_or_else(tokio::time::Instant::now)), if choice_check_at.is_some() => {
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
        }
    };

    // Запись закрывается до выхода из комнаты: участники успевают получить «запись остановлена».
    let mut notice = match end {
        End::Left => String::new(),
        End::Lost(notice) => notice,
    };
    if let Some(recorder) = recording.take() {
        announcer.announce(Signal::Stopped);
        if let Err(error) = recorder.stop().await {
            log::warn!("запись: {error}");
            if notice.is_empty() {
                notice = format!("Запись остановлена с ошибкой: {error}");
            }
        }
    }
    // Показ экрана снимается до выхода из комнаты; захват останавливается вместе с показом.
    if let Some(share) = share.take() {
        if let Err(error) = share.stop(&room).await {
            log::debug!("показ экрана не снят при выходе: {error}");
        }
    }
    // Идущий запуск показа останавливается; осиротевший после публикации трек снимается
    // обработчиком события о публикации.
    if let Some(starting) = share_starting.take() {
        starting.abort();
    }
    drop(viewer.take());
    frame.clear();
    announcer.finish(ANNOUNCE_FLUSH).await;
    let _ = room.close().await;
    drop(audio);
    let _ = tx.send(UiEvent::Left { notice });
    Ok(())
}

/// Чем закончилась встреча.
#[derive(Debug, PartialEq, Eq)]
enum End {
    /// Участник вышел сам.
    Left,
    /// Соединение оборвалось и не восстановилось; в значении — сообщение для окна.
    Lost(String),
}

fn disconnected_end(reason: DisconnectReason) -> End {
    match reason {
        DisconnectReason::ClientInitiated => End::Left,
        DisconnectReason::RoomClosed | DisconnectReason::RoomDeleted => End::Lost(ROOM_FINISHED.to_string()),
        reason => {
            log::warn!("отключён от комнаты: {reason:?}");
            End::Lost(CONNECTION_LOST.to_string())
        }
    }
}

/// Обрыв относится к записи, которая идёт сейчас. Сообщение прежнего писателя, дошедшее
/// после перезапуска записи, устарело: новая запись идёт в другой папке.
fn interruption_is_current(interrupted: &Path, active: Option<&Path>) -> bool {
    active.is_none_or(|folder| folder == interrupted)
}

/// Отправка сообщений о записи: строго по очереди и по одному за раз. Каждое ждёт, пока
/// откроется канал данных: при обрыве связи сообщения копятся, и «запись остановлена»
/// не должно обогнать «запись начата». Цикл сессии при этом ничего не ждёт.
struct Announcer {
    signals: mpsc::UnboundedSender<Signal>,
    task: tokio::task::JoinHandle<()>,
}

impl Announcer {
    fn start(room: &Room) -> Self {
        let (signals, mut queued) = mpsc::unbounded_channel();
        let participant = room.local_participant();
        let task = tokio::spawn(async move {
            while let Some(signal) = queued.recv().await {
                let packet = recording_indicator::message(signal, &participant.name());
                if let Err(error) = participant.publish_data(packet).await {
                    log::warn!("сообщение о записи не ушло: {error}");
                }
            }
        });
        Self { signals, task }
    }

    fn announce(&self, signal: Signal) {
        let _ = self.signals.send(signal);
    }

    /// Отправляет накопленные сообщения и останавливается; дольше `wait` не ждёт.
    async fn finish(self, wait: Duration) {
        drop(self.signals);
        let _ = tokio::time::timeout(wait, self.task).await;
    }
}

/// Заканчивает запись и сообщает окну, где лежат файлы.
async fn stop_recording(recorder: Recorder, tx: &mpsc::UnboundedSender<UiEvent>) {
    let folder = recorder.folder().to_path_buf();
    let finished = UiEvent::Recording(RecordingState::Finished(folder.clone()));
    match recorder.stop().await {
        Ok(()) => {
            let _ = tx.send(finished);
            let _ = tx.send(UiEvent::Notice(format!("Запись сохранена: {}", folder.display())));
        }
        Err(error) => {
            log::warn!("запись: {error}");
            let _ = tx.send(finished);
            let _ = tx.send(UiEvent::Notice(format!("Запись остановлена с ошибкой: {error}")));
        }
    }
}

/// Сообщение окна о записи, которую прервала ошибка.
fn interruption_notice(reason: InterruptReason, folder: &Path) -> String {
    let reason = match reason {
        InterruptReason::DiskFull => "закончилось место на диске",
        InterruptReason::WriteError => "ошибка записи",
    };
    format!("Запись остановлена: {reason}. Файлы: {}", folder.display())
}

/// Переводит ошибку подключения к комнате в сообщение окна и признак кнопки «Повторить».
fn join_failure(error_text: &str) -> (String, bool) {
    if error_text.contains(ROOM_FULL_MARKER) {
        (ROOM_FULL_TEXT.to_string(), false)
    } else {
        (format!("Не удалось войти в комнату: {error_text}"), true)
    }
}

/// Собирает список участников: первым идёт сам участник, остальные — по имени.
fn participants_event(
    local_identity: &str,
    local_name: &str,
    local_microphone_on: bool,
    speaking: &HashSet<String>,
    remote_rows: &[ParticipantRow],
) -> UiEvent {
    let mut rows: Vec<ParticipantRow> = remote_rows
        .iter()
        .cloned()
        .map(|mut row| {
            row.speaking = speaking.contains(&row.identity);
            row
        })
        .collect();
    rows.sort_by(|a, b| {
        a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.identity.cmp(&b.identity))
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
    UiEvent::Participants(rows)
}

/// Добавляет участника в конец списка или обновляет имя уже знакомого.
fn upsert_row(rows: &mut Vec<ParticipantRow>, identity: &str, name: &str) {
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
fn note_screen(rows: &mut [ParticipantRow], identity: &str, publication: &RemoteTrackPublication) {
    if publication.source() == TrackSource::Screenshare {
        set_screen_state(rows, identity, Some(codec_name(&publication.mime_type())));
    }
}

/// Что сверке подписок делать с экраном участника.
#[derive(Debug, PartialEq, Eq)]
enum Subscription {
    /// Подписка уже совпадает с выбором.
    Keep,
    /// Просить подписку: экран выбран, а клиент его ещё не просил.
    Subscribe,
    /// Снимать подписку: экран не выбран, а клиент ещё просил его или держит его трек.
    Unsubscribe,
    /// Экран выбран, подписка запрошена и трек получен: его можно показывать.
    Watch,
}

/// Решение сверки для одной публикации: `wanted` — выбран ли этот участник в «Смотрю»,
/// `desired` — просит ли клиент подписку сейчас, `attached` — пришёл ли уже трек.
fn subscription(wanted: bool, desired: bool, attached: bool) -> Subscription {
    match (wanted, desired, attached) {
        (true, true, true) => Subscription::Watch,
        (true, true, false) => Subscription::Subscribe,
        (true, false, _) => Subscription::Subscribe,
        (false, true, _) => Subscription::Unsubscribe,
        // Отписка могла не дойти до сервера, а трек остался прикреплённым: запрос повторяется.
        (false, false, true) => Subscription::Unsubscribe,
        (false, false, false) => Subscription::Keep,
    }
}

/// Подводит экраны под выбор в «Смотрю»: у клиента подписан ровно выбранный экран.
///
/// Комната подписывается на всё сама. Единственное место, где клиент меняет подписки на экраны:
/// сразу после выбора зрителя и затем с каждым тактом — так чужие экраны отписываются не позже
/// двух секунд, а потерянный запрос о выбранном экране повторяется, пока у него нет трека.
///
/// Каждый вызов `set_subscribed` SDK отправляет своим сообщением, и два вызова подряд доходят
/// до сервера в произвольном порядке. Поэтому запросы отправляются только те, что меняют
/// состояние клиента: отписка — когда клиент ещё просил подписку или держит чужой трек,
/// подписка — когда не просил.
///
/// Трек считается полученным, только если подписку клиент просил: трек может прийти позже
/// просьбы отписаться и остаться подключённым без действующей подписки — по такому кадры
/// не идут.
///
/// Возвращает трек выбранного экрана, если он получен.
/// Можно ли слать разворот подписки: с прошлого сигнала прошло не меньше `spacing`.
fn subscription_signal_allowed(last_signal: Option<Duration>, spacing: Duration) -> bool {
    last_signal.is_none_or(|since| since >= spacing)
}

fn sync_subscriptions(room: &Room, watch: &Watch, last_signal: &mut Option<Instant>) -> Option<RemoteVideoTrack> {
    let mut watched_track = None;
    for participant in room.remote_participants().values() {
        let wanted = watch.identity() == Some(participant.identity().as_str());
        for publication in participant.track_publications().into_values() {
            if publication.source() != TrackSource::Screenshare {
                continue;
            }
            let desired = publication.is_desired();
            let attached = publication.track().is_some();
            match subscription(wanted, desired, attached) {
                Subscription::Keep => {}
                Subscription::Subscribe | Subscription::Unsubscribe => {
                    // Встречный разворот сразу после сигнала откладывается до тика: порядок
                    // сообщений к серверу не гарантирован, побеждает пришедший последним.
                    let since = last_signal.map(|at| at.elapsed());
                    if subscription_signal_allowed(since, SUBSCRIPTION_SPACING) {
                        log::debug!(
                            "сверка: экран {} → {}",
                            participant.identity(),
                            if wanted { "запрашиваю подписку" } else { "отписываюсь" }
                        );
                        publication.set_subscribed(wanted);
                        *last_signal = Some(Instant::now());
                    }
                }
                Subscription::Watch => {
                    if let Some(RemoteTrack::Video(track)) = publication.track() {
                        watched_track = Some(track);
                    }
                }
            }
        }
    }
    watched_track
}

/// Пора ли разворачивать подписку сторожем застоя: зритель смотрит живой показ, но кадры
/// не приходят дольше `stall`, а предыдущая развёртка (если была) отстояла дольше `cooldown`.
/// Пауза с начала ожидания первого кадра (`None`) — не застой: повтор запроса и повторение
/// ключевого кадра сами доводят приём.
fn watch_is_stalled(
    idle: Option<Duration>,
    watching_live: bool,
    since_resubscribe: Option<Duration>,
    stall: Duration,
    cooldown: Duration,
) -> bool {
    watching_live
        && idle.is_some_and(|idle| idle >= stall)
        && since_resubscribe.is_none_or(|since| since >= cooldown)
}

/// Публикация экрана участника, чьё имя передано; `None`, если такого участника нет.
fn watched_publication(room: &Room, identity: Option<&str>) -> Option<RemoteTrackPublication> {
    let identity = identity?;
    room.remote_participants()
        .values()
        .find(|participant| participant.identity().as_str() == identity)?
        .track_publications()
        .into_values()
        .find(|publication| publication.source() == TrackSource::Screenshare)
}

/// Записывает, показывает ли участник экран и каким кодеком. Публикации не экрана не считаются.
fn set_screen_state(rows: &mut [ParticipantRow], identity: &str, codec: Option<&str>) {
    if let Some(row) = rows.iter_mut().find(|row| row.identity == identity) {
        row.screen_on = codec.is_some();
        row.screen_codec = codec.unwrap_or_default().to_string();
    }
}

/// Имя кодека из типа публикации: `video/VP8` даёт `VP8`.
fn codec_name(mime_type: &str) -> &str {
    mime_type.rsplit('/').next().unwrap_or(mime_type)
}

/// Публикует ли сам участник экран прямо сейчас.
fn local_shares_screen(local: &LocalParticipant) -> bool {
    local.track_publications().values().any(|publication| publication.source() == TrackSource::Screenshare)
}

/// Заканчивает показ и сообщает окну.
async fn stop_share(room: &Room, share: ScreenShare, tx: &mpsc::UnboundedSender<UiEvent>) {
    if let Err(error) = share.stop(room).await {
        log::warn!("показ экрана: {error}");
    }
    let _ = tx.send(UiEvent::Sharing(Sharing::Idle));
}

/// Записывает состояние одной публикации участника. Публикации не микрофона не считаются.
fn set_microphone_state(rows: &mut [ParticipantRow], identity: &str, source: TrackSource, active: bool) {
    if source != TrackSource::Microphone {
        return;
    }
    if let Some(row) = rows.iter_mut().find(|row| row.identity == identity) {
        row.microphone_on = active;
    }
}

/// Ставит или снимает публикацию микрофона. Выключенный микрофон не публикуется вовсе,
/// поэтому звук с него не покидает компьютер.
/// Микрофон публикуется при входе, только когда он включён и есть аудиоустройства.
fn publishes_microphone_at_join(audio_available: bool, microphone_on: bool) -> bool {
    audio_available && microphone_on
}

async fn set_microphone(
    room: &Room,
    audio: Option<&PlatformAudio>,
    published: &mut Option<TrackSid>,
    on: bool,
) -> Result<(), String> {
    match (on, published.clone()) {
        (true, None) => {
            let Some(audio) = audio else {
                return Err(MICROPHONE_UNAVAILABLE.to_string());
            };
            let track = LocalAudioTrack::create_audio_track("microphone", audio.rtc_source());
            let publication = room
                .local_participant()
                .publish_track(
                    LocalTrack::Audio(track),
                    TrackPublishOptions { source: TrackSource::Microphone, ..Default::default() },
                )
                .await
                .map_err(|error| error.to_string())?;
            *published = Some(publication.sid());
        }
        (false, Some(sid)) => {
            room.local_participant().unpublish_track(&sid).await.map_err(|error| error.to_string())?;
            *published = None;
        }
        _ => {}
    }
    Ok(())
}

/// Список микрофонов и устройств вывода. Без платформенного аудио оба пусты.
fn device_lists(audio: Option<&PlatformAudio>) -> (Vec<Device>, Vec<Device>) {
    let Some(audio) = audio else {
        return (Vec::new(), Vec::new());
    };
    let microphones = audio
        .recording_devices()
        .map(|device| Device { id: device.id.as_str().to_string(), name: device.name })
        .collect();
    let outputs = audio
        .playout_devices()
        .map(|device| Device { id: device.id.as_str().to_string(), name: device.name })
        .collect();
    (microphones, outputs)
}

/// Описывает устройства окну: список и идентификаторы выбранных. Выбранное устройство,
/// которого уже нет в списке, считается сброшенным на системное.
fn devices_event(lists: &(Vec<Device>, Vec<Device>), microphone: Option<&str>, output: Option<&str>) -> UiEvent {
    let (microphones, outputs) = lists;
    let present = |devices: &[Device], id: Option<&str>| {
        id.filter(|id| devices.iter().any(|device| device.id == *id)).map(str::to_string)
    };
    UiEvent::Devices {
        microphones: microphones.clone(),
        outputs: outputs.clone(),
        microphone: present(microphones, microphone),
        output: present(outputs, output),
    }
}

/// Название состояния соединения для окна.
fn connection_state_text(state: ConnectionState) -> &'static str {
    match state {
        ConnectionState::Connected => CONNECTION_CONNECTED,
        ConnectionState::Reconnecting => "Переподключение…",
        ConnectionState::Disconnected => "Отключено",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use livekit::prelude::{DisconnectReason, TrackSource};

    use super::*;

    fn row(identity: &str, name: &str) -> ParticipantRow {
        ParticipantRow {
            identity: identity.to_string(),
            name: name.to_string(),
            is_self: false,
            speaking: false,
            microphone_on: false,
            screen_on: false,
            screen_codec: String::new(),
        }
    }

    fn device(id: &str, name: &str) -> Device {
        Device { id: id.to_string(), name: name.to_string() }
    }

    #[test]
    fn full_room_is_not_retryable() {
        let text = "не удалось подключиться к серверу: signal failure: handshake error: 500 Internal Server Error";
        assert_eq!(join_failure(text), (ROOM_FULL_TEXT.to_string(), false));
    }

    #[test]
    fn other_join_failures_can_be_retried() {
        let (text, retryable) = join_failure("signal failure: transport connection error: отказано");
        assert_eq!(text, "Не удалось войти в комнату: signal failure: transport connection error: отказано");
        assert!(retryable);
    }

    #[test]
    fn self_comes_first_and_others_are_sorted_by_name() {
        let remotes = vec![row("b", "Вера"), row("a", "Анна"), row("c", "Борис")];
        let UiEvent::Participants(rows) = participants_event("me", "Я", true, &HashSet::new(), &remotes) else {
            panic!("ожидался список участников");
        };
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["Я", "Анна", "Борис", "Вера"]);
        assert!(rows[0].is_self && rows[0].microphone_on);
        assert!(rows[1..].iter().all(|row| !row.is_self && !row.microphone_on));
    }

    #[test]
    fn speaking_marks_only_listed_identities() {
        let remotes = vec![row("a", "Анна"), row("b", "Борис")];
        let speaking: HashSet<String> = ["me".to_string(), "b".to_string()].into_iter().collect();
        let UiEvent::Participants(rows) = participants_event("me", "Я", false, &speaking, &remotes) else {
            panic!("ожидался список участников");
        };
        assert_eq!(rows.iter().map(|row| row.speaking).collect::<Vec<_>>(), [true, false, true]);
    }

    #[test]
    fn upsert_adds_new_and_renames_known_participant() {
        let mut rows = Vec::new();
        upsert_row(&mut rows, "a", "Анна");
        upsert_row(&mut rows, "a", "Анна Петрова");
        upsert_row(&mut rows, "b", "Борис");
        let names: Vec<(&str, &str)> = rows.iter().map(|row| (row.identity.as_str(), row.name.as_str())).collect();
        assert_eq!(names, [("a", "Анна Петрова"), ("b", "Борис")]);
    }

    #[test]
    fn microphone_state_follows_only_microphone_publications() {
        let mut rows = vec![row("a", "Анна")];
        set_microphone_state(&mut rows, "a", TrackSource::Screenshare, true);
        assert!(!rows[0].microphone_on);
        set_microphone_state(&mut rows, "a", TrackSource::Microphone, true);
        assert!(rows[0].microphone_on);
        set_microphone_state(&mut rows, "a", TrackSource::Microphone, false);
        assert!(!rows[0].microphone_on);
    }

    #[test]
    fn microphone_at_join_publishes_only_when_enabled() {
        assert!(publishes_microphone_at_join(true, true));
        assert!(
            !publishes_microphone_at_join(true, false),
            "вход с выключенным микрофоном не публикует трек: публикация с немедленным снятием — две лишние переговорки"
        );
        assert!(!publishes_microphone_at_join(false, true), "без аудиоустройств публиковать нечего");
        assert!(!publishes_microphone_at_join(false, false));
    }

    #[test]
    fn screen_state_names_the_codec_and_clears_with_the_publication() {
        let mut rows = vec![row("a", "Анна")];
        set_screen_state(&mut rows, "a", Some("VP9"));
        assert!(rows[0].screen_on);
        assert_eq!(rows[0].screen_codec, "VP9");
        set_screen_state(&mut rows, "a", None);
        assert!(!rows[0].screen_on);
        assert_eq!(rows[0].screen_codec, "");
        // Неизвестному участнику состояние не заводится.
        set_screen_state(&mut rows, "b", Some("VP8"));
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn codec_name_is_cut_from_the_mime_type() {
        assert_eq!(codec_name("video/VP8"), "VP8");
        assert_eq!(codec_name("video/rtx"), "rtx");
        assert_eq!(codec_name("VP8"), "VP8");
    }

    #[test]
    fn subscription_signal_is_sent_at_most_once_per_spacing() {
        let spacing = Duration::from_secs(1);
        assert!(subscription_signal_allowed(None, spacing), "первый сигнал всегда можно");
        assert!(!subscription_signal_allowed(Some(Duration::from_millis(200)), spacing), "сигнал ушёл мгновение назад: встречный запрос откладывается до тика");
        assert!(subscription_signal_allowed(Some(Duration::from_millis(1200)), spacing), "с прошлого сигнала достаточно времени");
    }

    #[test]
    fn watch_stall_watchdog_fires_only_without_fresh_frames_and_not_before_cooldown() {
        let stall = Duration::from_secs(10);
        let cooldown = Duration::from_secs(15);
        assert!(!watch_is_stalled(None, true, None, stall, cooldown), "кадров не было вовсе: это обычное ожидание первого кадра");
        assert!(!watch_is_stalled(Some(Duration::from_secs(3)), true, None, stall, cooldown), "кадры идут недавно");
        assert!(watch_is_stalled(Some(Duration::from_secs(11)), true, None, stall, cooldown), "кадры встали: пора разворачивать подписку");
        assert!(!watch_is_stalled(Some(Duration::from_secs(11)), false, None, stall, cooldown), "живой показ не смотрят: сторож молчит");
        assert!(!watch_is_stalled(Some(Duration::from_secs(11)), true, Some(Duration::from_secs(5)), stall, cooldown), "развернулись недавно: ждём кулдаун");
        assert!(watch_is_stalled(Some(Duration::from_secs(11)), true, Some(Duration::from_secs(20)), stall, cooldown), "кулдаун вышел: можно разворачивать снова");
    }

    #[test]
    fn subscription_decision_covers_every_state() {
        use Subscription::{Keep, Subscribe, Unsubscribe, Watch};
        // Экран выбран:
        assert_eq!(subscription(true, true, true), Watch, "трек получен: его показывают");
        assert_eq!(subscription(true, true, false), Subscribe, "просил, а трека нет: запрос повторяется");
        assert_eq!(subscription(true, false, true), Subscribe, "не просил: подписка запрашивается");
        assert_eq!(subscription(true, false, false), Subscribe);
        // Экран не выбран:
        assert_eq!(subscription(false, true, true), Unsubscribe, "просил чужой экран: подписка снимается");
        assert_eq!(subscription(false, true, false), Unsubscribe);
        assert_eq!(subscription(false, false, true), Unsubscribe, "отписка не дошла, трек остался: запрос повторяется");
        assert_eq!(subscription(false, false, false), Keep, "чужой экран не смотрят и не просили");
    }

    #[test]
    fn selected_device_missing_from_list_is_reset_to_default() {
        let lists = (vec![device("m1", "Микрофон")], vec![device("s1", "Динамики"), device("s2", "Наушники")]);
        let UiEvent::Devices { microphone, output, .. } = devices_event(&lists, Some("gone"), Some("s2")) else {
            panic!("ожидался список устройств");
        };
        assert_eq!(microphone, None);
        assert_eq!(output, Some("s2".to_string()));
    }

    #[test]
    fn late_interruption_of_previous_recording_is_recognised() {
        let current = Path::new("C:/Записи/2026-11-24 12.00 room");
        assert!(interruption_is_current(current, Some(current)), "обрыв идущей записи");
        assert!(interruption_is_current(current, None), "записи нет: сообщение относится к последней");
        assert!(!interruption_is_current(Path::new("C:/Записи/прежняя"), Some(current)));
    }

    #[test]
    fn interruption_notice_names_the_reason_and_the_folder() {
        let folder = PathBuf::from("C:/Записи/встреча");
        assert_eq!(
            interruption_notice(InterruptReason::DiskFull, &folder),
            "Запись остановлена: закончилось место на диске. Файлы: C:/Записи/встреча"
        );
        assert_eq!(
            interruption_notice(InterruptReason::WriteError, &folder),
            "Запись остановлена: ошибка записи. Файлы: C:/Записи/встреча"
        );
    }

    #[test]
    fn disconnect_notice_names_the_cause() {
        assert_eq!(disconnected_end(DisconnectReason::ClientInitiated), End::Left);
        assert_eq!(disconnected_end(DisconnectReason::RoomDeleted), End::Lost(ROOM_FINISHED.to_string()));
        assert_eq!(disconnected_end(DisconnectReason::UnknownReason), End::Lost(CONNECTION_LOST.to_string()));
    }
}

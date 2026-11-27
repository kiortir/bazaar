use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) mod indicator;
pub(crate) mod recorder;
pub(crate) mod stats;

use anyhow::Context;
use kiotalk_core::link::Link;
use kiotalk_core::recording::InterruptReason;
use livekit::e2ee::{
    E2eeOptions, EncryptionType,
    key_provider::{KeyProvider, KeyProviderOptions},
};
use livekit::options::AudioEncoding;
use livekit::prelude::*;
use tokio::sync::mpsc;

use crate::{
    api,
    mic_tract::MicTract,
    devices::LevelMeter,
    screen_capture::{self, CaptureTarget, NOT_CONNECTED, ScreenShare},
    screen_cursor::{self, CursorState},
    screen_view::{LatestFrame, PreviewSink, ScreenTarget, Viewer, Watch},
    session::indicator::{Recorders, Signal},
    session::recorder::Recorder,
    session::stats::{Journal, INTERVAL},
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
/// Столько зритель живого показа ждёт кадры, прежде чем журнал предупредит: подписка
/// держится, поэтому пауза — это сеть или сервер, приём восстанавливается сам.
const WATCH_STALL: Duration = Duration::from_secs(10);
/// Ритм перерисовки окна, пока курсор показа едет: ~60 кадров в секунду.
const CURSOR_REPAINT: Duration = Duration::from_millis(16);
/// Подписочные сообщения SDK шлёт из отдельных задач, поэтому два встречных запроса подряд
/// доходят до сервера в произвольном порядке и побеждает последний (шаг 5: так терялся выбор;
/// 2026-11-24: так сторож сам рвал подписку true/false в одном тике). Развороты разводим по
/// тикам: не чаще одного сигнала за этот интервал.
const SUBSCRIPTION_SPACING: Duration = Duration::from_secs(1);

/// Ритм опроса тапа своего микрофона: индикатор уровня живой, около 20 раз в секунду.
const LEVEL_TICK: Duration = Duration::from_millis(50);
const CONNECTION_LOST: &str = "Связь с комнатой потеряна";
/// Отказ микрофона на входе (раздел 8): вход без микрофона.
const MICROPHONE_UNAVAILABLE: &str = "Микрофон недоступен: вы в комнате без микрофона";
/// Вывод не переключился: платформенного аудио нет.
const AUDIO_UNAVAILABLE: &str = "аудиоустройства недоступны";
/// Показ остановился сам: показываемый монитор или окно исчезли (раздел 8).
const SOURCE_GONE_NOTICE: &str = "Показ остановлен: источник исчез";

/// Состояние соединения, которое окно показывает сразу после входа.
pub(crate) const CONNECTION_CONNECTED: &str = "Подключено";

/// Сервер и комната kiotalk, в которые входит участник. Всё, что окно знает о комнате,
/// приходит из сведений о сервере, а не из LiveKit.
#[derive(Clone, Debug)]
pub struct Target {
    /// Ссылка на сервер: по её секрету сервис ссылок узнаёт участника.
    pub link: Link,
    /// Имя сервера: по нему называется папка записи.
    pub server_name: String,
    /// Идентификатор комнаты в сервисе ссылок и имя, каким его знает пользователь.
    pub room_id: String,
    pub room_name: String,
}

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
    /// Цель уменьшения кадров показа; окно пишет её, задача приёма читает.
    pub screen: Arc<ScreenTarget>,
    /// Последние образцы курсора по отправителям; окно читает при отрисовке.
    pub cursor: Arc<CursorState>,
    /// Последний кадр своего захвата для превью; поток захвата кладёт, окно забирает.
    pub preview: Arc<LatestFrame>,
    /// Цель уменьшения кадров своего превью; окно пишет, поток захвата читает.
    pub preview_target: Arc<ScreenTarget>,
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
    /// Включает или выключает улучшенное шумоподавление (DeepFilterNet 3) в тракте.
    SetEnhancedNoiseSuppression(bool),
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
    /// Идёт запись; `folder` — папка с файлами, `started_at` — момент старта (от него идёт таймер).
    Active { folder: PathBuf, started_at: Instant },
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

/// Отказ входа в комнату (спека сервера 8.6): почему не пустило и стоит ли повторять.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinError {
    /// Секрета ссылки нет в базе сервиса: ссылкой повторять нечего.
    InvalidLink,
    /// Сеть, таймаут или 5xx: сервис не ответил.
    Unavailable,
    /// Рукопожатие с сервером LiveKit не прошло; в значении — причина.
    Handshake(String),
    /// Код ответа сервиса, который клиент не разбирает.
    Status(u16),
}

impl JoinError {
    /// Переводит отказ сервиса ссылок в отказ входа: текст и «Повторить» наследуются.
    fn from_api(error: api::ApiError) -> Self {
        match error {
            api::ApiError::InvalidLink => Self::InvalidLink,
            api::ApiError::ServerUnavailable => Self::Unavailable,
            api::ApiError::UnexpectedStatus(code) => Self::Status(code),
            // Создание сервера к входу отношения не имеет: `fetch_token` так не отказывает.
            api::ApiError::BadOrganizerSecret => Self::Handshake(error.text()),
            api::ApiError::BadResponse => Self::Handshake("сервис вернул нечитаемый ответ".to_string()),
        }
    }

    /// Сообщение для окна.
    pub fn text(&self) -> String {
        match self {
            Self::Unavailable => "Сервер недоступен".to_string(),
            Self::InvalidLink => "Ссылка неверна. Попросите её у участников сервера.".to_string(),
            Self::Handshake(cause) => format!("Не удалось войти в комнату: {cause}"),
            Self::Status(code) => format!("Сервер вернул ошибку {code}"),
        }
    }

    /// «Повторить» показывается у всех отказов, кроме неверной ссылки: по ней повторять нечего.
    pub fn retryable(&self) -> bool {
        !matches!(self, Self::InvalidLink)
    }
}

#[derive(Debug)]
pub enum UiEvent {
    /// Комната открыта; `room` — её имя, каким его знает пользователь.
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
    /// Сообщение во встрече, не мешающее её продолжать: микрофон недоступен, устройство
    /// не переключилось; окно показывает тостом.
    Notice(String),
    /// Уровень сигнала своего микрофона 0…1; шлётся, когда изменился.
    MicLevel(f32),
    /// Показ не начался не из-за связи; окно открывает «Что показать» снова с причиной.
    ShareFailed { reason: String },
    /// Экран выбранного участника не принимается; основная область сообщает имя и причину.
    ScreenFailed { name: String, reason: String },
    /// Тост с кнопкой «Перейти»: запись остановлена, `folder` — папка с файлами.
    NoticeFolder { text: String, folder: PathBuf },
    /// Фактическое состояние улучшенного шумоподавления от тракта: недоступно — галочка
    /// в окне выключается (спека A9, раздел 4).
    EnhancedNoiseSuppression(bool),
    /// Встреча закончилась: участник вышел сам (`notice` пуста) или соединение оборвалось.
    Left { notice: String },
    /// Войти не удалось: отказ называет причину и решает, показывать ли «Повторить».
    JoinFailed(JoinError),
}

/// Берёт токен у сервиса по секрету ссылки и проводит встречу. Всё в одной tokio-задаче.
pub fn spawn(
    target: Target,
    name: String,
    microphone_on: bool,
    enhanced_noise_suppression_on: bool,
    sink: SessionSink,
    commands: mpsc::UnboundedReceiver<SessionCommand>,
    rt: &tokio::runtime::Handle,
) -> tokio::task::JoinHandle<()> {
    rt.spawn(async move {
        let SessionSink { events, repaint, frame, screen, cursor, preview, preview_target } = sink;
        let tx = events.clone();
        let failed = |error: JoinError| {
            let _ = tx.send(UiEvent::JoinFailed(error));
        };

        let (link, room_id) = (target.link.clone(), target.room_id.clone());
        let request = tokio::task::spawn_blocking(move || api::fetch_token(&link, &room_id, &name));
        let fetched = match request.await {
            Ok(Ok(fetched)) => fetched,
            Ok(Err(error)) => return failed(JoinError::from_api(error)),
            // Задача запроса прервалась (паника в блокирующем потоке): для участника это тот же
            // молчащий сервис — «Сервер недоступен» с «Повторить».
            Err(error) => {
                log::warn!("запрос токена прерван: {error}");
                return failed(JoinError::Unavailable);
            }
        };

        // Ключ шифрования берётся из ответа и живёт, пока живёт сессия.
        let params = JoinParams { url: fetched.url, token: fetched.token, key: fetched.key.to_vec() };
        let sink = SessionSink { events, repaint, frame, screen, cursor, preview, preview_target };
        if let Err(error) =
            run(params, &target, microphone_on, enhanced_noise_suppression_on, sink, commands).await
        {
            failed(JoinError::Handshake(format!("{error:#}")));
        }
    })
}

/// Подключается к комнате и обслуживает встречу, пока не случится `End`.
async fn run(
    params: JoinParams,
    target: &Target,
    microphone_on: bool,
    enhanced_noise_suppression_on: bool,
    sink: SessionSink,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) -> anyhow::Result<()> {
    let SessionSink { events: tx, repaint, frame, screen, cursor, preview, preview_target } = sink;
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
            notices.push("Аудиоустройства недоступны: списки устройств и вывод звука не работают".to_string());
            None
        }
    };

    // Идентификатор публикации трека микрофона: нет публикации — микрофон выключен.
    // Публикуется только включённый микрофон: иначе вход делал две лишние переговорки —
    // публикацию с немедленным снятием, на которых ломался ранний показ экрана.
    let mut published: Option<TrackSid> = None;
    let mut microphone: Option<String> = None;
    let mut tract: Option<MicTract> = None;
    let mut enhanced_noise_suppression = enhanced_noise_suppression_on;
    // Уровень своего микрофона: тап обработанных кадров тракта и накопитель уровня.
    let mut level_tap: Option<std::sync::mpsc::Receiver<Vec<i16>>> = None;
    let mut level_meter = LevelMeter::default();
    let mut level_sent = 0.0f32;
    // Ошибки тракта приходят из его задачи: захват не открылся, устройство исчезло на ходу.
    let (tract_failed_tx, mut tract_failed_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    // Ошибки улучшенного шумоподавления: тракт продолжает работать на RNNoise.
    let (enhanced_failed_tx, mut enhanced_failed_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    if microphone_on {
        if let Err(error) = set_microphone(&room, &mut tract, microphone.clone(), enhanced_noise_suppression, &tract_failed_tx, &enhanced_failed_tx, &mut published, true).await {
            log::warn!("микрофон: {error}");
            notices.push(MICROPHONE_UNAVAILABLE.to_string());
        }
    }
    sync_level_tap(&tract, false, &mut level_tap, &mut level_meter);

    let _ = tx.send(UiEvent::Connected { room: target.room_name.clone() });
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

    let mut devices_tick =
        tokio::time::interval_at(tokio::time::Instant::now() + DEVICES_REFRESH, DEVICES_REFRESH);
    let mut announce_tick = tokio::time::interval(ANNOUNCE);
    // Журнал входящего звука: раз в INTERVAL по каждому чужому микрофону строка
    // уровня debug о потерях, джиттере и сокрытиях (спека A1).
    let mut sound_tick = tokio::time::interval(INTERVAL);
    let mut level_tick = tokio::time::interval(LEVEL_TICK);
    let mut sound_journal = Journal::default();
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
                    viewer = Some(Viewer::start(track, frame.clone(), screen.clone(), repaint.clone()));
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
                            // Показывающий вышел: образцы его курсора больше не нужны.
                            cursor.forget(&identity);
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
                        // Свой микрофон в запись идёт подпиской на обработанные кадры тракта:
                        // там то, что ушло в эфир. Чтение живёт, пока трек опубликован.
                        if let (Some(recording), Some(tract)) = (&mut recording, &tract) {
                            if let Err(error) = recording.attach_local(tract.add_tap()) {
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
                    }
                    RoomEvent::DataReceived { payload, topic, participant: Some(participant), .. } => {
                        let identity = participant.identity().to_string();
                        // Курсор показа: Lossy-пакет, устаревшие отбрасываются по seq.
                        if topic.as_deref() == Some(screen_cursor::TOPIC) {
                            if let Some(sample) = screen_cursor::parse(&payload) {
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
                let command = match command {
                    Some(command) => command,
                    None => break End::Left,
                };
                match command {
                    SessionCommand::Leave => break End::Left,
                    SessionCommand::SetMicrophone(on) => {
                        // Включение во время переподключения публикует трек в мёртвую комнату:
                        // после восстановления связи микрофон остаётся выключенным.
                        let mut replaced = false;
                        if on && published.is_none() && room.connection_state() != ConnectionState::Connected {
                            let _ = tx.send(UiEvent::Notice("Не удалось включить микрофон: соединение восстанавливается".to_string()));
                        } else {
                            match set_microphone(&room, &mut tract, microphone.clone(), enhanced_noise_suppression, &tract_failed_tx, &enhanced_failed_tx, &mut published, on).await {
                                Ok(installed) => replaced = installed,
                                Err(error) => {
                                    log::warn!("микрофон: {error}");
                                    let verb = if on { "включить" } else { "выключить" };
                                    let _ = tx.send(UiEvent::Notice(format!("Не удалось {verb} микрофон: {error}")));
                                }
                            }
                        }
                        sync_level_tap(&tract, replaced, &mut level_tap, &mut level_meter);
                        send_participants!();
                    }
                    SessionCommand::SelectMicrophone(id) => {
                        // Выбор запоминается даже при выключенном микрофоне: включение стартует
                        // тракт на выбранном устройстве. С трактом — перезапуск захвата на ходу.
                        if let Some(tract) = &tract {
                            tract.switch_device(Some(id.clone()));
                        }
                        microphone = Some(id);
                        devices_now = device_lists(audio.as_ref());
                        let _ = tx.send(devices_event(&devices_now, microphone.as_deref(), output.as_deref()));
                    }
                    SessionCommand::SetEnhancedNoiseSuppression(on) => {
                        enhanced_noise_suppression = on;
                        if let Some(tract) = &tract {
                            tract.set_enhanced_noise_suppression(on);
                        }
                    }
                    SessionCommand::SelectOutput(id) => {
                        let result = match &audio {
                            None => Err(AUDIO_UNAVAILABLE.to_string()),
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
                            match Recorder::start(&room, &remote_rows, &parent, &target.server_name, interrupted_tx.clone()) {
                                Ok(recorder) => {
                                    announcer.announce(Signal::Started);
                                    // Момент старта — от него идёт таймер в окне (6.3).
                                    let state =
                                        RecordingState::Active { folder: recorder.folder().to_path_buf(), started_at: Instant::now() };
                                    let _ = tx.send(UiEvent::Recording(state));
                                    let mut recorder = recorder;
                                    // Запись начинается при включённом микрофоне: подписывается
                                    // на обработанные кадры тракта.
                                    if let Some(tract) = &tract {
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
                            let preview = PreviewSink::new(preview.clone(), preview_target.clone(), repaint.clone());
                            share_starting = Some(tokio::spawn(async move {
                                let _ = started_tx.send(ScreenShare::start(&local, target, failed, preview).await);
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
            error = tract_failed_rx.recv() => {
                let error = match error {
                    Some(error) => error,
                    None => break End::Lost("тракт микрофона прервался без причины".to_string()),
                };
                log::warn!("тракт микрофона: {error}");
                // Тракт уже остановлен: публикация без источника кадров — тишина в эфире.
                // Тракт чистим безусловно: во время переподключения публикация могла быть
                // снята SDK раньше смерти тракта.
                if let Some(sid) = published.take() {
                    let _ = room.local_participant().unpublish_track(&sid).await;
                }
                tract = None;
                sync_level_tap(&tract, false, &mut level_tap, &mut level_meter);
                let _ = tx.send(UiEvent::Notice(format!("Микрофон недоступен: {error}")));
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
                    stop_share(&room, started, &tx).await;
                    let _ = tx.send(UiEvent::Notice(SOURCE_GONE_NOTICE.to_string()));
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
            // Журнал входящего звука: статистику не достали (ошибка, тайм-аут) — строка
            // просто не пишется, встрече это не мешает.
            _ = sound_tick.tick() => {
                sound_journal.log(&room).await;
            }
            // Уровень своего микрофона: окно показывает его в поповере устройств.
            _ = level_tick.tick() => {
                let level = drain_level(level_tap.as_ref(), &mut level_meter);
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
        if let Err(error) = recorder.stop().await {
            log::warn!("запись: {error}");
            if notice.is_empty() {
                notice = format!("Запись остановлена с ошибкой: {error}");
            }
        } else {
            // Запись закрылась до выхода: тост уходит раньше `Left`, когда окно ещё в комнате,
            // но рисуется уже в лобби — отступ тостов выбирается при отрисовке по `in_room()` (решение 23).
            let _ = tx.send(UiEvent::NoticeFolder { text: recording_stopped_notice(&folder), folder });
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
    screen.set(None);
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
    if reason == DisconnectReason::ClientInitiated {
        return End::Left;
    }
    // Всё остальное — не по воле участника: обрыв сети, закрытие или удаление комнаты LiveKit,
    // например после перезапуска сервера. Комната kiotalk вечная, для участника это один обрыв.
    log::warn!("отключён от комнаты: {reason:?}");
    End::Lost(CONNECTION_LOST.to_string())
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
                let packet = indicator::message(signal, &participant.name());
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
            // Тост с папкой и кнопкой «Перейти» (решение 23).
            let _ = tx.send(UiEvent::NoticeFolder { text: recording_stopped_notice(&folder), folder });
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

/// Сливает кадры тапа тракта в накопитель уровня и возвращает уровень 0…1. Кадров не было —
/// уровень продолжает спадать (индикатор не замирает); тапа нет — ноль.
fn drain_level(tap: Option<&std::sync::mpsc::Receiver<Vec<i16>>>, meter: &mut LevelMeter) -> f32 {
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
fn sync_level_tap(tract: &Option<MicTract>, replaced: bool, tap: &mut Option<std::sync::mpsc::Receiver<Vec<i16>>>, meter: &mut LevelMeter) {
    level_tap_follows(tract.is_some(), replaced, tap, meter, || {
        tract.as_ref().expect("тракт есть: тап открывается у него").add_tap()
    });
}

/// Ядро «тап следует за трактом» без самого тракта (настоящий тракт для теста требует захват
/// аудиоустройства): тап переоткрывается, когда его нет или когда тракт заменён (`replaced`);
/// без тракта тапа нет, накопитель сброшен.
fn level_tap_follows(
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

/// Тост об остановленной записи: куда легли файлы (6.3, решение 23).
fn recording_stopped_notice(folder: &Path) -> String {
    format!("Запись остановлена. Файлы: {}", folder.display())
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

/// Можно ли слать разворот подписки: с прошлого сигнала прошло не меньше `spacing`.
fn subscription_signal_allowed(last_signal: Option<Duration>, spacing: Duration) -> bool {
    last_signal.is_none_or(|since| since >= spacing)
}

/// Подписка держится на весь показ: «Смотрю» управляет только приёмом, чужие экраны не
/// отписываются. Повторная подписка после отписки не восстанавливает приём (2026-11-24:
/// offer и answer здоровы, трек в клиент не приходит; лечат только переподключение или
/// републикация), поэтому надёжность показа дороже экономии канала.
fn sync_subscriptions(room: &Room, watch: &Watch, last_signal: &mut Option<Instant>) -> Option<RemoteVideoTrack> {
    let mut watched_track = None;
    for participant in room.remote_participants().values() {
        let watched = watch.identity() == Some(participant.identity().as_str());
        for publication in participant.track_publications().into_values() {
            if publication.source() != TrackSource::Screenshare {
                continue;
            }
            if !publication.is_desired() || publication.track().is_none() {
                let since = last_signal.map(|at| at.elapsed());
                if subscription_signal_allowed(since, SUBSCRIPTION_SPACING) {
                    log::debug!("сверка: экран {} → запрашиваю подписку", participant.identity());
                    publication.set_subscribed(true);
                    *last_signal = Some(Instant::now());
                }
            }
            if watched {
                if let Some(RemoteTrack::Video(track)) = publication.track() {
                    watched_track = Some(track);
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
/// Застой кадров приёма: зритель смотрит живой показ, а кадры не приходят дольше `stall`.
fn frames_stalled(idle: Option<Duration>, watching_live: bool, stall: Duration) -> bool {
    watching_live && idle.is_some_and(|idle| idle >= stall)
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

/// Публикует или снимает трек микрофона; `Ok(true)` — установлен новый тракт (републикация
/// микрофона после снятия): прежний брошен, тапу уровня нужен новый. Трек создаётся из
/// собственного тракта (`MicTract`): встроенная обработка SDK выключена, обработка — в тракте.
async fn set_microphone(
    room: &Room,
    tract: &mut Option<MicTract>,
    device: Option<String>,
    enhanced_noise_suppression: bool,
    failures: &tokio::sync::mpsc::UnboundedSender<String>,
    enhanced_failures: &tokio::sync::mpsc::UnboundedSender<String>,
    published: &mut Option<TrackSid>,
    on: bool,
) -> Result<bool, String> {
    let installed = match (on, published.clone()) {
        (true, None) => {
            let new_tract = MicTract::start(device, enhanced_noise_suppression, failures.clone(), enhanced_failures.clone())?;
            let track = LocalAudioTrack::create_audio_track("microphone", new_tract.rtc_source());
            let publication = match room
                .local_participant()
                .publish_track(LocalTrack::Audio(track), microphone_publish_options())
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
            room.local_participant().unpublish_track(&sid).await.map_err(|error| error.to_string())?;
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
fn microphone_publish_options() -> TrackPublishOptions {
    TrackPublishOptions {
        source: TrackSource::Microphone,
        dtx: false,
        audio_encoding: Some(AudioEncoding { max_bitrate: 64_000 }),
        ..Default::default()
    }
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
    use crate::api::ApiError;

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
    fn join_errors_name_their_texts_and_retryability() {
        assert_eq!(JoinError::Unavailable.text(), "Сервер недоступен");
        assert!(JoinError::Unavailable.retryable());
        assert_eq!(
            JoinError::InvalidLink.text(),
            "Ссылка неверна. Попросите её у участников сервера."
        );
        assert!(!JoinError::InvalidLink.retryable(), "по ссылке повторять нечего");
        assert_eq!(JoinError::Handshake("тик".into()).text(), "Не удалось войти в комнату: тик");
        assert!(JoinError::Handshake("тик".into()).retryable());
        assert_eq!(JoinError::Status(500).text(), "Сервер вернул ошибку 500");
        assert!(JoinError::Status(400).retryable()); // «как сейчас»: прочие коды тоже дают «Повторить»
    }

    #[test]
    fn api_errors_map_to_join_errors() {
        assert_eq!(JoinError::from_api(ApiError::InvalidLink), JoinError::InvalidLink);
        assert_eq!(JoinError::from_api(ApiError::ServerUnavailable), JoinError::Unavailable);
        assert_eq!(JoinError::from_api(ApiError::UnexpectedStatus(404)), JoinError::Status(404));
        assert_eq!(
            JoinError::from_api(ApiError::BadResponse),
            JoinError::Handshake("сервис вернул нечитаемый ответ".into())
        );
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
    fn microphone_publish_options_match_the_specification() {
        let options = microphone_publish_options();
        assert_eq!(options.source, TrackSource::Microphone);
        assert!(!options.dtx, "DTX выключен: фраза после паузы кодируется с самого начала");
        let encoding = options.audio_encoding.expect("битрейт задан явно");
        assert_eq!(encoding.max_bitrate, 64_000, "потолок 64 кбит/с — запас на шум микрофона");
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
    fn screen_frames_stall_is_detected_only_while_watching_live() {
        let stall = Duration::from_secs(10);
        assert!(!frames_stalled(None, true, stall), "кадров не было вовсе: это обычное ожидание первого кадра");
        assert!(!frames_stalled(Some(Duration::from_secs(3)), true, stall), "кадры идут недавно");
        assert!(frames_stalled(Some(Duration::from_secs(11)), true, stall), "кадры встали: журнал предупреждает");
        assert!(!frames_stalled(Some(Duration::from_secs(11)), false, stall), "живой показ не смотрят: сторож молчит");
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
    fn level_follows_the_tap_and_decays_without_frames() {
        let (frames, tap) = std::sync::mpsc::channel();
        let mut meter = LevelMeter::default();
        assert_eq!(drain_level(Some(&tap), &mut meter), 0.0, "кадров нет — ноль");
        let loud: Vec<i16> = (0..480).map(|i| if i % 2 == 0 { 32_767 } else { -32_768 }).collect();
        frames.send(loud).unwrap();
        assert!(drain_level(Some(&tap), &mut meter) > 0.9, "громкий кадр поднимает уровень");
        let level = (0..200).map(|_| drain_level(Some(&tap), &mut meter)).last().expect("200 опросов");
        assert_eq!(level, 0.0, "без кадров уровень спадает до нуля, а не замирает");
        assert_eq!(drain_level(None, &mut LevelMeter::default()), 0.0, "тапа нет — микрофон выключен");
    }

    #[test]
    fn replaced_tract_reopens_the_tap_while_the_old_one_is_set() {
        // Републикация микрофона после снятия: старый тракт брошен (отправитель его тапа умер),
        // но тап в `Some` — синхронизация обязана переоткрыть его у нового тракта.
        let (old_frames, old_tap) = std::sync::mpsc::channel::<Vec<i16>>();
        drop(old_frames);
        let mut tap = Some(old_tap);
        let mut meter = LevelMeter::default();
        let (new_frames, new_tap) = std::sync::mpsc::channel::<Vec<i16>>();
        level_tap_follows(true, true, &mut tap, &mut meter, || new_tap);
        let loud: Vec<i16> = (0..480).map(|i| if i % 2 == 0 { 32_767 } else { -32_768 }).collect();
        new_frames.send(loud).unwrap();
        assert!(drain_level(tap.as_ref(), &mut meter) > 0.9, "новый тап приносит кадры нового тракта");
    }

    #[test]
    fn unchanged_tract_keeps_its_tap() {
        // Без замены живой тап остаётся: новый не открывается.
        let (frames, tap_rx) = std::sync::mpsc::channel::<Vec<i16>>();
        let mut tap = Some(tap_rx);
        let mut meter = LevelMeter::default();
        level_tap_follows(true, false, &mut tap, &mut meter, || panic!("живой тап не переоткрывается"));
        frames.send(vec![0i16; 480]).unwrap();
        assert_eq!(drain_level(tap.as_ref(), &mut meter), 0.0, "кадр тишины — уровень нулевой, тап прежний");
    }

    #[test]
    fn recording_and_share_notices_read_as_in_the_spec() {
        assert_eq!(
            recording_stopped_notice(Path::new("C:/Записи/встреча")),
            "Запись остановлена. Файлы: C:/Записи/встреча"
        );
        assert_eq!(MICROPHONE_UNAVAILABLE, "Микрофон недоступен: вы в комнате без микрофона");
        assert_eq!(SOURCE_GONE_NOTICE, "Показ остановлен: источник исчез");
    }

    #[test]
    fn active_recording_carries_its_start() {
        let before = Instant::now();
        let state = RecordingState::Active { folder: PathBuf::from("C:/Записи"), started_at: Instant::now() };
        let RecordingState::Active { folder, started_at } = state else { panic!("запись идёт") };
        assert_eq!(folder, PathBuf::from("C:/Записи"));
        assert!(started_at >= before, "момент старта приходит с состоянием записи");
    }

    #[test]
    fn any_disconnect_not_by_the_user_is_a_lost_connection() {
        assert_eq!(disconnected_end(DisconnectReason::ClientInitiated), End::Left);
        // Закрытие или удаление комнаты LiveKit — например, перезапущен сервер: для участника
        // это тот же обрыв, а не «встреча завершена»: комната вечная.
        assert_eq!(disconnected_end(DisconnectReason::RoomDeleted), End::Lost(CONNECTION_LOST.to_string()));
        assert_eq!(disconnected_end(DisconnectReason::RoomClosed), End::Lost(CONNECTION_LOST.to_string()));
        assert_eq!(disconnected_end(DisconnectReason::UnknownReason), End::Lost(CONNECTION_LOST.to_string()));
    }
}

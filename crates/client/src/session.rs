use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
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
};

/// Так часто обновляется список устройств: так подхватываются наушники, подключённые во встрече.
const DEVICES_REFRESH: Duration = Duration::from_secs(2);
/// Пока идёт запись, сообщение о ней повторяется так часто: его получают вошедшие позже
/// и переподключившиеся участники.
const ANNOUNCE: Duration = Duration::from_secs(5);
/// Столько выход из встречи ждёт отправки последних сообщений о записи.
const ANNOUNCE_FLUSH: Duration = Duration::from_secs(1);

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

/// Строка списка участников. Первая строка — сам участник.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParticipantRow {
    pub identity: String,
    pub name: String,
    pub is_self: bool,
    pub speaking: bool,
    pub microphone_on: bool,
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
    tx: mpsc::UnboundedSender<UiEvent>,
    commands: mpsc::UnboundedReceiver<SessionCommand>,
    rt: &tokio::runtime::Handle,
) -> tokio::task::JoinHandle<()> {
    rt.spawn(async move {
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
        if let Err(error) = run(params, tx.clone(), commands).await {
            let (text, retryable) = join_failure(&format!("{error:#}"));
            failed(text, retryable);
        }
    })
}

/// Подключается к комнате и обслуживает встречу, пока не случится `End`.
async fn run(
    params: JoinParams,
    tx: mpsc::UnboundedSender<UiEvent>,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) -> anyhow::Result<()> {
    let key_provider = KeyProvider::with_shared_key(KeyProviderOptions::default(), params.key);
    let mut options = RoomOptions::default();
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
    let mut published: Option<TrackSid> = None;
    if audio.is_some() {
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

    let end = loop {
        tokio::select! {
            event = events.recv() => {
                let event = match event {
                    Some(event) => event,
                    None => break End::Lost(CONNECTION_LOST.to_string()),
                };
                match event {
                    RoomEvent::ConnectionStateChanged(state) => {
                        reconnecting = state == ConnectionState::Reconnecting;
                        let _ = tx.send(UiEvent::ConnectionChanged(connection_state_text(state).to_string()));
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
                        set_microphone_state(&mut remote_rows, &identity, publication.source(), active);
                        send_participants!();
                    }
                    RoomEvent::TrackUnpublished { publication, participant } => {
                        let identity = participant.identity().to_string();
                        set_microphone_state(&mut remote_rows, &identity, publication.source(), false);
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
                    RoomEvent::LocalTrackPublished { publication, track, .. }
                    | RoomEvent::LocalTrackRepublished { publication, track, .. }
                        if publication.source() == TrackSource::Microphone => {
                        published = Some(publication.sid());
                        if let (Some(recording), LocalTrack::Audio(track)) = (&mut recording, track) {
                            recording.capture(&local_identity, track.rtc_track());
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
                        if publication.source() == TrackSource::Microphone {
                            if let (Some(recording), RemoteTrack::Audio(track)) = (&mut recording, track) {
                                recording.capture(&participant.identity().to_string(), track.rtc_track());
                            }
                        }
                    }
                    RoomEvent::TrackUnsubscribed { publication, participant, .. } => {
                        if publication.source() == TrackSource::Microphone {
                            if let Some(recording) = &mut recording {
                                recording.detach(&participant.identity().to_string());
                            }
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
                        if let Err(error) = set_microphone(&room, audio.as_ref(), &mut published, on).await {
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
                            Ok(()) => microphone = Some(id),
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
        }),
    }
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

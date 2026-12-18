//! Запись встречи на диск: писатель в отдельном потоке, чтение дорожек и итог для сессии.

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

use futures_util::StreamExt;
use kiotalk_core::recording::manifest::{InterruptReason, Status};
use kiotalk_core::recording::{Recording, RecordingError, SAMPLE_RATE};
use livekit::prelude::*;
use livekit::webrtc::{audio_frame::AudioFrame, audio_stream::native::NativeAudioStream, audio_track::RtcAudioTrack};
use tokio::{
    sync::{mpsc::UnboundedSender, oneshot},
    task::JoinHandle as Task,
};

use crate::session::{ParticipantRow, Target};

/// Так часто писатель сверяет дорожки со временем.
const TICK: Duration = Duration::from_millis(100);
/// Столько нить пересылки ждёт кадр между проверками сигнала остановки. Живой тракт
/// присылает кадры каждые ~10 мс — сигнал замечается по следующему кадру; интервал
/// нужен, только если кадры встали (застрявший захват): и тогда ожидание незаметно.
const FORWARD_POLL: Duration = Duration::from_millis(50);
/// Столько сессия ждёт от писателя подтверждения, что файлы закрыты. Меньше запасного таймера
/// окна (`EXIT_GRACE` в `app.rs`): окно не закроется раньше, чем сессия сдастся сама.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// Команда писателю. Не блокирует отправителя.
enum Message {
    Joined {
        at: Instant,
        identity: String,
        name: String,
    },
    Left {
        at: Instant,
        identity: String,
    },
    /// Кадр дорожки: 48 кГц, моно; `at` — когда кадр получен от SDK.
    Audio {
        identity: String,
        at: Instant,
        samples: Vec<i16>,
    },
    /// Заканчивает запись и отвечает, когда файлы закрыты.
    Stop {
        at: Instant,
        reply: oneshot::Sender<Result<(), RecordingError>>,
    },
}

/// Запись прервана ошибкой. К этому моменту файлы закрыты, в манифесте стоит `interrupted`.
#[derive(Debug)]
pub struct Interrupted {
    pub reason: InterruptReason,
    pub folder: PathBuf,
}

/// Идущая запись.
pub struct Recorder {
    tx: Sender<Message>,
    /// Задачи, читающие дорожки; ключ — идентификатор участника.
    captures: HashMap<String, Task<()>>,
    /// SID меняется при новом входе той же учётки, даже если пропущен выход.
    connections: HashMap<String, String>,
    /// Чтение СВОЕГО микрофона: подписка на кадры тракта.
    local: Option<LocalReading>,
    /// Идентификатор своего участника: файл микрофона — его первая дорожка.
    local_identity: String,
    folder: PathBuf,
}

/// Чтение своего микрофона: обработанные кадры тракта и нить пересылки писателю.
struct LocalReading {
    identity: String,
    /// Сигнал «эфир кончился»: нить пересылки уходит по нему, не дожидаясь смерти
    /// тракта. Заглушенный микрофон тракт не роняет — без сигнала `join` в
    /// `detach_local` ждал бы, пока тракт умрёт, и висел бы вечно.
    stopped: Arc<AtomicBool>,
    forwarding: Option<thread::JoinHandle<()>>,
}

impl Recorder {
    /// Начинает запись: создаёт папку `<дата время> <title>` и файлы, запускает писателя.
    /// Свой микрофон — первая дорожка, дальше те, кто уже в комнате: в порядке `remotes`,
    /// кого в нём нет — по алфавиту.
    /// Ошибку писатель пришлёт в `interrupted`, и тогда запись нужно считать закончившейся.
    pub fn start(
        room: &Room,
        remotes: &[ParticipantRow],
        parent: &Path,
        target: &Target,
        interrupted: UnboundedSender<Interrupted>,
    ) -> Result<Self, RecordingError> {
        let started = Instant::now();
        let local = room.local_participant();
        // Папка называется по имени сервера; техническое имя комнаты LiveKit уходит только в манифест.
        let start_time = SystemTime::now();
        let recording = Recording::start(parent, &target.server_name, &room.name(), start_time)?;
        let journal = target.journal.as_ref().map(|profile| {
            let started_at_ms = start_time
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            let entry = profile.entry(
                &recording,
                &target.server_id,
                &target.room_id,
                room.maybe_sid().map(|id| id.to_string()),
                u64::try_from(started_at_ms).unwrap_or_default(),
            );
            (profile.clone(), entry)
        });
        let folder = recording.folder().to_path_buf();
        let (tx, rx) = mpsc::channel();
        let stranded = folder.clone();
        let writer = thread::Builder::new().name("recording".to_string()).spawn(move || {
            let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Пишем в том же потоке до обработки Stop. Отказ журнала не прерывает локальную запись.
                if let Some((profile, entry)) = journal
                    && let Err(error) = profile.remember(&entry)
                {
                    log::warn!("не удалось сохранить начало встречи в журнале ({:?})", error.kind());
                }
                write_loop(recording, &rx, started, &interrupted);
            }));
            // Писатель упал: сессия должна узнать, что записи больше нет.
            if written.is_err() {
                let stopped = Interrupted {
                    reason: InterruptReason::WriteError,
                    folder: stranded,
                };
                let _ = interrupted.send(stopped);
            }
        });
        if let Err(error) = writer {
            return Err(RecordingError::Folder(folder, error));
        }
        let mut recorder = Self {
            tx,
            captures: HashMap::new(),
            connections: HashMap::new(),
            local: None,
            local_identity: local.identity().to_string(),
            folder,
        };

        let identity = recorder.local_identity.clone();
        recorder.joined_at(&identity, &local.name(), started);
        // Кто в записи, решает комната, а `remotes` задаёт порядок: участник, о котором
        // сессия ещё не успела узнать, тоже должен попасть в файлы.
        let participants = room.remote_participants();
        let present: Vec<String> = participants
            .values()
            .map(|participant| participant.identity().to_string())
            .collect();
        for identity in recording_order(remotes, &present) {
            #[expect(
                clippy::expect_used,
                reason = "инвариант: идентификатор взят из этой же карты участников, между получением и поиском она не менялась"
            )]
            let participant = participants
                .get(&ParticipantIdentity::from(identity.as_str()))
                .expect("взято из карты");
            recorder.observe(&identity, &participant.name(), participant.sid().to_string(), started);
            if let Some(track) = remote_microphone(participant) {
                recorder.capture(&identity, track.rtc_track());
            }
        }
        Ok(recorder)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Сверка после перерыва сети также восстанавливает пропущенное подключение.
    pub(crate) fn present(&mut self, participant: &RemoteParticipant) {
        let identity = participant.identity().to_string();
        if self.observe(
            &identity,
            &participant.name(),
            participant.sid().to_string(),
            Instant::now(),
        ) && let Some(track) = remote_microphone(participant)
        {
            self.capture(&identity, track.rtc_track());
        }
    }

    fn observe(&mut self, identity: &str, name: &str, connection: String, at: Instant) -> bool {
        if self.connections.get(identity) == Some(&connection) {
            return false;
        }
        if self.connections.contains_key(identity) {
            self.left_at(identity, at);
        }
        self.connections.insert(identity.to_owned(), connection);
        self.joined_at(identity, name, at);
        true
    }

    // Затор диска не должен сдвигать начало дорожки и момент выхода участника.
    fn joined_at(&self, identity: &str, name: &str, at: Instant) {
        let _ = self.tx.send(Message::Joined {
            at,
            identity: identity.to_string(),
            name: name.to_string(),
        });
    }

    /// Участник вышел: его файл заканчивается.
    pub fn left(&mut self, identity: &str) {
        self.left_at(identity, Instant::now());
    }

    fn left_at(&mut self, identity: &str, at: Instant) {
        self.connections.remove(identity);
        self.detach(identity);
        let _ = self.tx.send(Message::Left {
            at,
            identity: identity.to_string(),
        });
    }

    /// Подключает чтение дорожки — своего или удалённого микрофона.
    pub fn capture(&mut self, identity: &str, track: RtcAudioTrack) {
        self.detach(identity);
        #[expect(
            clippy::cast_possible_wrap,
            reason = "инвариант: SAMPLE_RATE — 48 000 Гц, константа заведомо положительна и влезает в i32"
        )]
        let rate = SAMPLE_RATE as i32;
        let mut stream = NativeAudioStream::new(track, rate, 1);
        let tx = self.tx.clone();
        let identity = identity.to_string();
        self.captures.insert(
            identity.clone(),
            tokio::spawn(async move {
                while let Some(frame) = stream.next().await {
                    // Время кадра отмечается здесь: затор писателя не должен превращаться в тишину.
                    let audio = Message::Audio {
                        identity: identity.clone(),
                        at: Instant::now(),
                        samples: mono(&frame),
                    };
                    if tx.send(audio).is_err() {
                        break;
                    }
                }
            }),
        );
    }

    /// Подключает запись СВОЕГО микрофона: готовые обработанные кадры тракта (`tract.rs`).
    /// Запись ведёт то, что услышали участники; фильтр выключен — те же кадры без обработки.
    /// Повторный вызов заменяет подписку: так звучит включение микрофона при идущей записи.
    /// Прежняя нить уходит по сигналу остановки — замена не ждёт смерти тракта.
    pub fn attach_local(&mut self, incoming: mpsc::Receiver<Vec<i16>>) -> Result<(), String> {
        self.detach_local();
        let identity = self.local_identity.clone();
        let tx = self.tx.clone();
        let stopped = Arc::new(AtomicBool::new(false));
        let forwarding = thread::Builder::new()
            .name("recording-local".to_string())
            .spawn({
                let stopped = Arc::clone(&stopped);
                move || loop {
                    match incoming.recv_timeout(FORWARD_POLL) {
                        Ok(samples) => {
                            // Сигнал проверяется до пересылки: кадры, пришедшие после
                            // «эфир кончился», в запись не попадают. Не пересланное
                            // попутно теряется — это меньше кадра тишины.
                            if stopped.load(Ordering::Relaxed) {
                                break;
                            }
                            let audio = Message::Audio {
                                identity: identity.clone(),
                                at: Instant::now(),
                                samples,
                            };
                            if tx.send(audio).is_err() {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {
                            if stopped.load(Ordering::Relaxed) {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .map_err(|error| format!("нить пересылки: {error}"))?;
        self.local = Some(LocalReading {
            identity: self.local_identity.clone(),
            stopped,
            forwarding: Some(forwarding),
        });
        Ok(())
    }

    /// Снимает чтение дорожки: микрофон выключили или подписка снялась.
    pub fn detach(&mut self, identity: &str) {
        if let Some(task) = self.captures.remove(identity) {
            task.abort();
        }
        if self.local.as_ref().is_some_and(|local| local.identity == identity) {
            self.detach_local();
        }
    }

    /// Останавливает чтение своего микрофона, если оно шло.
    fn detach_local(&mut self) {
        if let Some(mut local) = self.local.take() {
            // Сигнал будит нить пересылки даже при живом тракте: тракт уберёт свой
            // канал при следующей отправке (приёмник дропается нитью по концу цикла).
            // Пересылку дожидаемся, чтобы хвост не попал в новую запись.
            local.stopped.store(true, Ordering::Relaxed);
            if let Some(forwarding) = local.forwarding.take() {
                let _ = forwarding.join();
            }
        }
    }

    /// Заканчивает запись и ждёт, пока файлы закрыты и манифест дописан.
    pub async fn stop(self) -> Result<(), RecordingError> {
        let folder = self.folder.clone();
        let (reply, done) = oneshot::channel();
        if self
            .tx
            .send(Message::Stop {
                at: Instant::now(),
                reply,
            })
            .is_err()
        {
            return Err(writer_gone(&folder));
        }
        drop(self);
        match tokio::time::timeout(STOP_TIMEOUT, done).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(writer_gone(&folder)),
            Err(_) => Err(RecordingError::File(
                folder.join("manifest.json"),
                io::Error::new(io::ErrorKind::TimedOut, "писатель не закрыл файлы за три секунды"),
            )),
        }
    }
}

impl Drop for Recorder {
    /// Без `stop`: чтение дорожек снимается, и писатель закрывает запись, когда канал опустеет.
    fn drop(&mut self) {
        self.detach_local();
        for (_, task) in self.captures.drain() {
            task.abort();
        }
    }
}

fn writer_gone(folder: &Path) -> RecordingError {
    let stopped = io::Error::other("писатель записи уже остановился");
    RecordingError::File(folder.join("manifest.json"), stopped)
}

/// Идентификаторы участников записи: кто есть в списке сессии — в его порядке (порядок
/// появления), кто в комнате есть, а в списке ещё нет — после них по алфавиту.
fn recording_order(listed: &[ParticipantRow], present: &[String]) -> Vec<String> {
    let known = |identity: &str| listed.iter().any(|row| row.identity == identity);
    let mut order: Vec<String> = listed
        .iter()
        .filter(|row| present.contains(&row.identity))
        .map(|row| row.identity.clone())
        .collect();
    let mut unlisted: Vec<String> = present.iter().filter(|identity| !known(identity)).cloned().collect();
    unlisted.sort();
    order.extend(unlisted);
    order
}

/// Микрофон удалённого участника, если он опубликован. Выключенный тоже читается:
/// он несёт тишину или ничего, а после включения звук пойдёт в тот же файл.
fn remote_microphone(participant: &RemoteParticipant) -> Option<RemoteAudioTrack> {
    let publication = participant
        .track_publications()
        .into_values()
        .find(|publication| publication.source() == TrackSource::Microphone)?;
    match publication.track()? {
        RemoteTrack::Audio(track) => Some(track),
        RemoteTrack::Video(_) => None,
    }
}

/// Отсчёты кадра одной дорожкой: каналы усредняются. Поток запрошен в формате 48 кГц моно,
/// поэтому на практике кадр уже моно.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "усреднение каналов даёт отсчёт в диапазоне i16 по построению; каналов у кадра WebRTC — единицы"
)]
fn mono(frame: &AudioFrame<'_>) -> Vec<i16> {
    let channels = frame.num_channels as usize;
    if channels <= 1 {
        return frame.data.to_vec();
    }
    (0..frame.samples_per_channel as usize)
        .map(|index| {
            let sum: i32 = (0..channels)
                .map(|channel| i32::from(frame.data[index * channels + channel]))
                .sum();
            (sum / channels as i32) as i16
        })
        .collect()
}

/// Работа писателя: пишет кадры и раз в `TICK` сверяет дорожки со временем, пока канал не закрыт.
/// Сверка ждёт, пока в очереди есть кадры: после затора — антивирус, медленный диск —
/// опоздавшие кадры дописываются подряд, и вставлять вместо них тишину не нужно.
fn write_loop(
    recording: Recording,
    rx: &mpsc::Receiver<Message>,
    started: Instant,
    interrupted: &UnboundedSender<Interrupted>,
) {
    let mut recording = recording;
    let mut next_tick = TICK;
    // Сообщение, взятое из очереди проверкой «не осталось ли ещё»: обрабатывается следующим.
    let mut queued: Option<Message> = None;
    loop {
        let message = match queued.take() {
            Some(message) => Some(message),
            None => match rx.recv_timeout(next_tick.saturating_sub(started.elapsed())) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                // Канал закрыли без команды — запись всё равно закрываем как завершённую.
                Err(RecvTimeoutError::Disconnected) => {
                    if let Err(error) = recording.finish(started.elapsed(), Status::Complete, None) {
                        log::error!("запись закрыта с ошибкой: {error}");
                    }
                    return;
                }
            },
        };
        if let Some(message) = message {
            let outcome = match message {
                Message::Joined { identity, name, at } => {
                    recording.participant_joined(&identity, &name, at.duration_since(started))
                }
                Message::Left { identity, at } => recording.participant_left(&identity, at.duration_since(started)),
                Message::Audio { identity, at, samples } => {
                    recording.write(&identity, &samples, at.duration_since(started))
                }
                Message::Stop { at, reply } => {
                    let _ = reply.send(recording.finish(at.duration_since(started), Status::Complete, None));
                    return;
                }
            };
            if let Err(error) = outcome {
                abort(recording, started.elapsed(), &error, interrupted);
                return;
            }
            queued = rx.try_recv().ok();
        }
        if queued.is_none() && started.elapsed() >= next_tick {
            next_tick = started.elapsed() + TICK;
            if let Err(error) = recording.tick(started.elapsed()) {
                abort(recording, started.elapsed(), &error, interrupted);
                return;
            }
        }
    }
}

/// Запись прервана ошибкой: закрывает файлы со статусом `interrupted` и сообщает сессии.
fn abort(recording: Recording, now: Duration, error: &RecordingError, interrupted: &UnboundedSender<Interrupted>) {
    let reason = match error {
        RecordingError::File(_, cause) => InterruptReason::of(cause),
        RecordingError::NotEnoughSpace(_) | RecordingError::Folder(..) => InterruptReason::WriteError,
    };
    log::error!("запись прервана: {error}");
    let folder = recording.folder().to_path_buf();
    if let Err(close_error) = recording.interrupt(now, reason) {
        log::error!("запись закрыта с ошибкой: {close_error}");
    }
    let _ = interrupted.send(Interrupted { reason, folder });
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn temp_parent() -> PathBuf {
        let unique = format!(
            "kiotalk-recorder-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        fs::create_dir_all(&path).unwrap();
        path
    }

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

    fn frame(data: Vec<i16>, channels: u32, samples_per_channel: u32) -> AudioFrame<'static> {
        AudioFrame {
            data: data.into(),
            sample_rate: SAMPLE_RATE,
            num_channels: channels,
            samples_per_channel,
        }
    }

    #[test]
    fn mono_frame_is_taken_as_is() {
        assert_eq!(mono(&frame(vec![1, -2, 3], 1, 3)), vec![1, -2, 3]);
    }

    #[test]
    fn stereo_frame_is_averaged() {
        // Два кадра по два канала: (левый, правый), (левый, правый).
        assert_eq!(mono(&frame(vec![10, 20, -30, -40], 2, 2)), vec![15, -35]);
    }

    #[test]
    fn recording_order_follows_session_list_and_adds_unlisted_participants() {
        let listed = [row("b", "Борис"), row("a", "Анна"), row("gone", "Вышедший")];
        let present = ["c".to_string(), "a".to_string(), "b".to_string()];
        assert_eq!(recording_order(&listed, &present), ["b", "a", "c"]);
        assert_eq!(recording_order(&listed, &["a".to_string()]), ["a"]);
        assert_eq!(recording_order(&[], &[] as &[String]), Vec::<String>::new());
    }

    #[test]
    fn a_changed_connection_creates_a_new_track_even_if_the_departure_was_missed() {
        let (tx, rx) = mpsc::channel();
        let mut recorder = Recorder {
            tx,
            captures: HashMap::new(),
            connections: HashMap::new(),
            local: None,
            local_identity: "author".into(),
            folder: PathBuf::new(),
        };
        let start = Instant::now();
        let back = start + Duration::from_secs(1);
        assert!(recorder.observe("a", "Анна", "one".into(), start));
        assert!(!recorder.observe("a", "Анна", "one".into(), back));
        assert!(recorder.observe("a", "Анна", "two".into(), back));
        assert!(matches!(rx.try_recv(),Ok(Message::Joined{at,..}) if at==start));
        assert!(matches!(rx.try_recv(),Ok(Message::Left{at,..}) if at==back));
        assert!(matches!(rx.try_recv(),Ok(Message::Joined{at,..}) if at==back));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn queued_frames_are_written_whole_without_silence() {
        let parent = temp_parent();
        let recording = Recording::start(&parent, "Штаб", "room1", SystemTime::now()).unwrap();
        let folder = recording.folder().to_path_buf();
        let (tx, rx) = mpsc::channel();
        let (interrupted_tx, _interrupted_rx) = tokio::sync::mpsc::unbounded_channel();
        // Одна шкала времени для входа, звука и остановки. Иначе при медленном
        // создании файлов первые синтетические кадры окажутся раньше входа.
        let started = Instant::now();
        tx.send(Message::Joined {
            at: started,
            identity: "me".to_string(),
            name: "Я".to_string(),
        })
        .unwrap();
        // Полсекунды кадров поступают в очередь быстрее реального времени, как после затора.
        for step in 0..50 {
            let audio = Message::Audio {
                identity: "me".to_string(),
                at: started + Duration::from_millis(10 * (step + 1)),
                samples: vec![7; 480],
            };
            tx.send(audio).unwrap();
        }
        let (reply, done) = oneshot::channel();
        tx.send(Message::Stop {
            at: started + Duration::from_millis(500),
            reply,
        })
        .unwrap();
        // К началу чтения все кадры уже ждут в очереди, как после затора.
        let writer = thread::spawn(move || write_loop(recording, &rx, started, &interrupted_tx));
        tokio::time::timeout(STOP_TIMEOUT, done)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        writer.join().unwrap();

        let file = fs::read(folder.join("01_track.wav")).unwrap();
        let data_bytes = u32::from_le_bytes(file[40..44].try_into().unwrap()) as usize;
        assert_eq!(file.len(), 44 + data_bytes, "заголовок сходится с файлом");
        // 50 кадров по 10 мс идут подряд, без тишины между ними.
        let tone = 2 * 50 * 480;
        assert_eq!(data_bytes, tone, "ровно полсекунды звука");
        assert!(
            file[44..44 + tone].chunks(2).all(|pair| pair == [7, 0]),
            "тишины между кадрами нет"
        );
        fs::remove_dir_all(parent).unwrap();
    }

    #[tokio::test]
    async fn writer_closes_files_on_stop() {
        let parent = temp_parent();
        let recording = Recording::start(&parent, "Штаб", "room1", SystemTime::now()).unwrap();
        let folder = recording.folder().to_path_buf();
        let (tx, rx) = mpsc::channel();
        let (interrupted_tx, _interrupted_rx) = tokio::sync::mpsc::unbounded_channel();
        let writer = thread::spawn(move || write_loop(recording, &rx, Instant::now(), &interrupted_tx));
        tx.send(Message::Joined {
            at: Instant::now(),
            identity: "me".to_string(),
            name: "Я".to_string(),
        })
        .unwrap();
        let audio = |at: Instant| Message::Audio {
            identity: "me".to_string(),
            at,
            samples: vec![7; 480],
        };
        tx.send(audio(Instant::now())).unwrap();
        let (reply, done) = oneshot::channel();
        tx.send(Message::Stop {
            at: Instant::now(),
            reply,
        })
        .unwrap();
        tokio::time::timeout(STOP_TIMEOUT, done)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        writer.join().unwrap();

        let file = fs::read(folder.join("01_track.wav")).unwrap();
        assert!(file.len() >= 44 + 960, "кадр 10 мс записан: {}", file.len());
        let data_bytes = u32::from_le_bytes(file[40..44].try_into().unwrap()) as usize;
        assert_eq!(file.len(), 44 + data_bytes, "заголовок сходится с файлом");
        let manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(folder.join("manifest.json")).unwrap()).unwrap();
        let verified = kiotalk_core::recording::seal::open(&folder).unwrap();
        assert_eq!(verified.recording_id, manifest["recording_id"]);
        assert_eq!(manifest["status"], "complete");
        assert_eq!(manifest["participants"][0]["file"], "01_track.wav");
        fs::remove_dir_all(parent).unwrap();
    }
}

//! Зонд аудиотракта: повторяет путь микрофона клиента (PlatformAudio/ADM, E2EE, публикация)
//! и измеряет, что реально идёт по путям записи и связи. Временный инструмент разбора:
//! в приложение не входит, после разбора удалить.
//!
//! Проверяет три вещи:
//! 1. Отдаёт ли свой ADM-трек кадры в `NativeAudioStream` (путь записи своего микрофона).
//! 2. Идёт ли звук на другого участника и перестаёт ли после снятия публикации («микрофон выкл»).
//! 3. Одинакова ли пара процессов, читающих один микрофон (по RMS/пикам их захватов).
//!
//! Запуск: по одному процессу на участника, в одной комнате.
//!   `KIOTALK_SERVER_LINK`=<ссылка на сервер> \
//!   cargo run -p kiotalk-client --example `audio_probe` -- <имя> <секунды> [`выкл_на_секунде`] [метка] [`guid_устройства`] [`переключить_на_секунде`]
//! Комната у сервера одна, поэтому `[метка]` только называет папку результатов.
//! Пример: `audio_probe ЗондА 40 0 probe-24` и `audio_probe ЗондБ 40 15 probe-24`
//! С переключением: `audio_probe ЗондА 30 x probe-24 {0.0.1.00000000}.{...} 10`
//! Во время прогона у микрофона нужно говорить и щёлкать мышью.

// Отладочный инструмент: печатает в терминал и разворачивает ошибки.
#![expect(
    clippy::print_stdout,
    clippy::unwrap_used,
    reason = "зонд разбирает путь аудио вживую: вывод в терминал — его назначение"
)]

use std::{
    collections::BTreeMap,
    fs::File,
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use futures_util::StreamExt;
use livekit::e2ee::{
    E2eeOptions, EncryptionType,
    key_provider::{KeyProvider, KeyProviderOptions},
};
use livekit::prelude::*;
use livekit::webrtc::audio_stream::native::NativeAudioStream;
use livekit::webrtc::stats::RtcStats;

// Обмен ссылки на токен — тот же код, что у клиента: фасад lib.rs.
use kiotalk_client::{api, compat::Link};

/// Меняет секрет ссылки на токен и ключ шифрования тем же кодом, что и клиент.
/// Ссылку на сервер зонд берёт из `KIOTALK_SERVER_LINK`.
fn fetch_token(name: &str) -> anyhow::Result<(String, String, [u8; 32])> {
    let link_text = std::env::var("KIOTALK_SERVER_LINK").context("укажите ссылку на сервер в KIOTALK_SERVER_LINK")?;
    // Вход по ссылке выключен (снято в У6): разбор всегда отказывает — зонд завершится
    // честным сообщением, как и клиент.
    let link = match Link::parse(&link_text) {
        Ok(link) => link,
        Err(error) => {
            #[expect(clippy::print_stderr, reason = "пример — ручной инструмент, вывод без лога")]
            #[expect(
                clippy::exit,
                reason = "пример — ручной инструмент: отказ входа завершает процесс с кодом 2"
            )]
            {
                eprintln!("{error}");
                std::process::exit(2);
            }
        }
    };
    let fetched =
        api::fetch_token(&link, "default", name).map_err(|error| anyhow::anyhow!("запрос токена: {}", error.text()))?;
    Ok((fetched.url, fetched.token, fetched.key))
}

/// WAV-файл дорожки: заголовок 44 байта, данные дополняются, размеры латятся в конце.
struct Wav {
    file: File,
    samples: u64,
}

impl Wav {
    fn create(path: &Path) -> std::io::Result<Self> {
        let mut file = File::create(path)?;
        let rate = 48_000u32;
        let mut header = [0u8; 44];
        header[0..4].copy_from_slice(b"RIFF");
        header[8..12].copy_from_slice(b"WAVE");
        header[12..16].copy_from_slice(b"fmt ");
        header[16..20].copy_from_slice(&16u32.to_le_bytes());
        header[20..22].copy_from_slice(&1u16.to_le_bytes());
        header[22..24].copy_from_slice(&1u16.to_le_bytes());
        header[24..28].copy_from_slice(&rate.to_le_bytes());
        header[28..32].copy_from_slice(&(rate * 2).to_le_bytes());
        header[32..34].copy_from_slice(&2u16.to_le_bytes());
        header[34..36].copy_from_slice(&16u16.to_le_bytes());
        header[36..40].copy_from_slice(b"data");
        file.write_all(&header)?;
        file.flush()?;
        Ok(Self { file, samples: 0 })
    }

    fn append(&mut self, samples: &[i16]) {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        if self.file.write_all(&bytes).is_ok() {
            self.samples += samples.len() as u64;
        }
    }

    fn finish(mut self) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "инвариант формата WAV: размер данных дорожки зонда — минуты звука, заведомо влезает в u32"
        )]
        let data_bytes = (self.samples * 2) as u32;
        let _ = self.file.seek(SeekFrom::Start(4));
        let _ = self.file.write_all(&data_bytes.saturating_add(36).to_le_bytes());
        let _ = self.file.seek(SeekFrom::Start(40));
        let _ = self.file.write_all(&data_bytes.to_le_bytes());
        let _ = self.file.flush();
    }
}

/// Метрики одного потока кадров: считает читатель в своей задаче.
#[derive(Default)]
struct Metrics {
    frames: u64,
    samples: u64,
    sum_sq: f64,
    peak: i16,
    /// Отсчётов с прошлого вывода, чтобы отличать живой поток от остановившегося.
    window_samples: u64,
}

impl Metrics {
    fn add(&mut self, samples: &[i16]) {
        self.frames += 1;
        self.samples += samples.len() as u64;
        self.window_samples += samples.len() as u64;
        for &sample in samples {
            let v = i32::from(sample);
            self.sum_sq += f64::from(v * v);
            if sample.abs() > self.peak {
                self.peak = sample.abs();
            }
        }
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "метрики зонда — диагностика на глаз: точность u64 сверх f64 не нужна"
    )]
    fn rms(&self) -> f64 {
        if self.samples == 0 {
            return 0.0;
        }
        (self.sum_sq / self.samples as f64).sqrt()
    }
}

type Shared = Arc<Mutex<BTreeMap<String, Metrics>>>;

/// Читает поток дорожки в свою задачу: пишет WAV и копит метрики.
fn spawn_reader(label: String, stream: NativeAudioStream, wav: Wav, shared: Shared) {
    tokio::spawn(async move {
        let mut stream = stream;
        let mut wav = wav;
        while let Some(frame) = stream.next().await {
            // Кадр 10 мс при 48 кГц; каналы усредняются, как в записи клиента.
            let channels = frame.num_channels as usize;
            let samples: Vec<i16> = if channels <= 1 {
                frame.data.to_vec()
            } else {
                (0..frame.samples_per_channel as usize)
                    .map(|index| {
                        let sum: i32 = (0..channels)
                            .map(|ch| i32::from(frame.data[index * channels + ch]))
                            .sum();
                        #[expect(
                            clippy::cast_possible_truncation,
                            clippy::cast_possible_wrap,
                            reason = "усреднение каналов даёт отсчёт в диапазоне i16 по построению; каналов у кадра WebRTC — единицы"
                        )]
                        let sample = (sum / channels as i32) as i16;
                        sample
                    })
                    .collect()
            };
            let mut metrics = shared.lock().unwrap();
            metrics.entry(label.clone()).or_default().add(&samples);
            wav.append(&samples);
        }
        wav.finish();
    });
}

#[expect(
    clippy::too_many_lines,
    reason = "зонд — линейный сценарий прогона: одна select-петля со всеми измерениями, резать её — терять читаемость отладочного инструмента"
)]
async fn join(
    name: &str,
    seconds: u64,
    off_at: Option<u64>,
    _room: &str,
    out: &Path,
    switch_to: Option<&str>,
    switch_at: Option<u64>,
) -> anyhow::Result<()> {
    let (url, token, key) = fetch_token(name)?;
    let key_provider = KeyProvider::with_shared_key(KeyProviderOptions::default(), key.to_vec());
    let mut options = RoomOptions::default();
    options.encryption = Some(E2eeOptions {
        encryption_type: EncryptionType::Gcm,
        key_provider,
    });
    // То же, что в session.rs с b1fb914: single-PC режим подмешивает stereo=1 в fmtp opus
    // и создаёт коллизии кодеков в BUNDLE на каждой ре-неготиации.
    options.single_peer_connection = false;
    let (room, mut events) = Room::connect(&url, &token, options).await.context("подключение")?;
    room.e2ee_manager().set_enabled(true);

    // Тот же источник, что в session.rs: платформенный ADM.
    let audio = PlatformAudio::new().context("PlatformAudio")?;
    for device in audio.recording_devices() {
        println!("[{name}] микрофон: {} ({})", device.name, device.id);
    }
    for device in audio.playout_devices() {
        println!("[{name}] вывод: {} ({})", device.name, device.id);
    }
    println!(
        "[{name}] обработка: AEC={:?} AGC={:?} NS={:?}",
        audio.active_aec_type(),
        audio.active_agc_type(),
        audio.active_ns_type()
    );

    let track = LocalAudioTrack::create_audio_track("microphone", audio.rtc_source());
    let publication = room
        .local_participant()
        .publish_track(
            LocalTrack::Audio(track.clone()),
            TrackPublishOptions {
                source: TrackSource::Microphone,
                ..Default::default()
            },
        )
        .await
        .context("публикация микрофона")?;
    println!("[{name}] микрофон опубликован: {}", publication.sid());

    let shared: Shared = Arc::default();
    let out = out.to_path_buf();
    let local_wav = Wav::create(&out.join(format!("{name}-local.wav")))?;
    let local_stream = NativeAudioStream::new(track.rtc_track(), 48_000, 1);
    spawn_reader(format!("{name}:local"), local_stream, local_wav, shared.clone());

    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(seconds);
    let mut stat_next = tokio::time::Instant::now() + Duration::from_secs(5);
    // Снятие публикации на заданной секунде: то же, что «микрофон выкл» в клиенте.
    let off_instant = off_at.map(|at| tokio::time::Instant::now() + Duration::from_secs(at));
    let switch_instant = switch_at.map(|at| tokio::time::Instant::now() + Duration::from_secs(at));
    let mut published_sid = Some(publication.sid());
    let mut off_done = off_instant.is_none();
    let mut switch_done = switch_instant.is_none();

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Some(RoomEvent::TrackSubscribed { track, publication, participant, .. }) => {
                    if publication.source() == TrackSource::Microphone {
                        if let RemoteTrack::Audio(track) = track {
                            let identity = participant.identity().to_string();
                            println!("[{name}] подписан на микрофон {} ({})", participant.name(), identity);
                            let wav = Wav::create(&out.join(format!("{name}-{identity}.wav")))?;
                            let stream = NativeAudioStream::new(track.rtc_track(), 48_000, 1);
                            spawn_reader(format!("{name}:{identity}"), stream, wav, shared.clone());
                        }
                    }
                }
                Some(RoomEvent::LocalTrackUnpublished { publication, .. }) => {
                    println!("[{name}] публикация снята: {}", publication.sid());
                    published_sid = None;
                }
                Some(RoomEvent::TrackUnsubscribed { publication, participant, .. }) => {
                    if publication.source() == TrackSource::Microphone {
                        println!("[{name}] чужой микрофон отписан: {}", participant.name());
                    }
                }
                Some(RoomEvent::ConnectionStateChanged(state)) => {
                    println!("[{name}] соединение: {state:?}");
                }
                _ => {}
            },
            () = tokio::time::sleep_until(deadline) => break,
            () = async {
                match off_instant {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending::<()>().await,
                }
            }, if !off_done => {
                off_done = true;
                if let Some(sid) = published_sid.take() {
                    println!("[{name}] снимаю публикацию (микрофон выкл) на секунде {}", started.elapsed().as_secs());
                    if let Err(error) = room.local_participant().unpublish_track(&sid).await {
                        println!("[{name}] ошибка снятия: {error}");
                    }
                }
            }
            () = async {
                match switch_instant {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending::<()>().await,
                }
            }, if !switch_done => {
                switch_done = true;
                let Some(guid) = switch_to else { continue };
                println!("[{name}] переключаю микрофон на {guid} (секунда {})", started.elapsed().as_secs());
                let id = RecordingDeviceId::from_unchecked_guid(guid);
                match audio.switch_recording_device(&id) {
                    Ok(()) => println!("[{name}] переключение микрофона: ОК"),
                    Err(error) => println!("[{name}] переключение микрофона: ОШИБКА: {error}"),
                }
            }
            () = tokio::time::sleep_until(stat_next) => {
                stat_next += Duration::from_secs(5);
                // Замок не должен жить до await статистики ниже: читаем метрики в отдельной области.
                {
                    let mut metrics = shared.lock().unwrap();
                    for (label, metric) in metrics.iter_mut() {
                        println!(
                            "[{name}] t={:>3}s {label:<22} кадры={:>4} отсчёты={:>7} RMS={:7.1} пик={:>5} за_окно={}",
                            started.elapsed().as_secs(),
                            metric.frames,
                            metric.samples,
                            metric.rms(),
                            metric.peak,
                            metric.window_samples,
                        );
                        metric.window_samples = 0;
                    }
                }
                if let Ok(stats) = room.get_stats().await {
                    for stat in stats.publisher_stats.iter().chain(stats.subscriber_stats.iter()) {
                        match stat {
                            RtcStats::OutboundRtp(outbound) => println!("[{name}] отдача: {outbound:?}"),
                            RtcStats::InboundRtp(inbound) => println!("[{name}] приём: {inbound:?}"),
                            _ => {}
                        }
                    }
                }
            }
        }
    }
    println!("[{name}] конец прогона");
    let _ = room.close().await;
    drop(audio);
    Ok(())
}

fn main() -> anyhow::Result<()> {
    env_logger::init();
    let mut args = std::env::args().skip(1);
    let name = args.next().unwrap_or_else(|| "ЗондА".to_string());
    let seconds: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(40);
    let off_at: Option<u64> = args.next().and_then(|v| v.parse().ok());
    let room = args.next().unwrap_or_else(|| {
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        format!("probe-{}", secs / 86400)
    });
    let switch_to = args.next();
    let switch_at: Option<u64> = args.next().and_then(|v| v.parse().ok());

    let out_dir = PathBuf::from("target").join("audio-probe").join(&room);
    std::fs::create_dir_all(&out_dir)?;
    println!(
        "[{name}] комната={room} секунд={seconds} выкл_на={off_at:?} файлы={}",
        out_dir.display()
    );
    println!("[{name}] говорите у микрофона и щёлкайте мышью, пока идёт прогон");

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    rt.block_on(async move {
        if let Err(error) = join(&name, seconds, off_at, &room, &out_dir, switch_to.as_deref(), switch_at).await {
            println!("[{name}] ошибка: {error:#}");
        }
    });
    Ok(())
}

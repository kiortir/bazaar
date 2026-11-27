//! Запись встречи: файл дорожки в WAV на участника и `manifest.json`.

use std::{
    fs::{self, File},
    io::{self, BufWriter, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use chrono::DateTime;
use serde::Serialize;

use crate::files::{overwrite_in_place, replace_file};

/// Частота записи, Гц. Файл — WAV, PCM 16 бит, моно.
pub const SAMPLE_RATE: u32 = 48_000;
/// Столько байт должно быть свободно на диске, чтобы начать запись.
pub const MIN_FREE_BYTES: u64 = 200 * 1024 * 1024;
/// Настолько дорожка может отстать от времени, прежде чем писатель дополнит её тишиной.
pub const MAX_LAG: Duration = Duration::from_millis(100);
/// Так часто обновляются заголовки WAV и манифест.
pub const REFRESH_PERIOD: Duration = Duration::from_secs(5);

const MANIFEST_FILE: &str = "manifest.json";
const WAV_HEADER_BYTES: u64 = 44;
/// Тишина дописывается кусками по 100 мс.
const SILENCE: [u8; SAMPLE_RATE as usize * 2 / 10] = [0; SAMPLE_RATE as usize * 2 / 10];
const MEGABYTE: u64 = 1024 * 1024;

/// Состояние записи в манифесте.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Recording,
    Complete,
    Interrupted,
}

/// Почему запись прервалась.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InterruptReason {
    DiskFull,
    WriteError,
}

impl InterruptReason {
    /// Причина ошибки записи: закончилось место на диске или что-то ещё.
    pub fn of(error: &io::Error) -> Self {
        // Windows: ERROR_HANDLE_DISK_FULL и ERROR_DISK_FULL; Unix: ENOSPC.
        #[cfg(windows)]
        let disk_full = matches!(error.raw_os_error(), Some(39 | 112));
        #[cfg(not(windows))]
        let disk_full = error.raw_os_error() == Some(28);
        if disk_full {
            Self::DiskFull
        } else {
            Self::WriteError
        }
    }
}

/// Формат файлов дорожек, как он записан в манифесте.
#[derive(Debug, Serialize)]
pub struct AudioFormat {
    pub format: &'static str,
    pub sample_rate: u32,
    pub channels: u16,
    pub bits: u16,
}

/// Одна дорожка в манифесте.
#[derive(Debug, Serialize)]
pub struct Participant {
    pub file: String,
    pub name: String,
    pub identity: String,
    /// Время появления дорожки в записи, UTC.
    pub joined_at: String,
    /// Время выхода участника, UTC; `None`, пока он в записи.
    pub left_at: Option<String>,
}

/// Содержимое `manifest.json`.
#[derive(Debug, Serialize)]
pub struct Manifest {
    pub format_version: u32,
    pub room: String,
    pub status: Status,
    /// Причина прерывания; `None`, если запись не прерывалась.
    pub interrupted_reason: Option<InterruptReason>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub audio: AudioFormat,
    pub participants: Vec<Participant>,
}

#[derive(Debug, thiserror::Error)]
pub enum RecordingError {
    /// На диске свободно меньше `MIN_FREE_BYTES`; в значении — сколько свободно, байт.
    #[error("на диске свободно {} МБ, нужно не меньше {} МБ", .0 / MEGABYTE, MIN_FREE_BYTES / MEGABYTE)]
    NotEnoughSpace(u64),
    /// Папку записи не удалось создать или узнать свободное место.
    #[error("не удалось создать папку {0}: {1}")]
    Folder(PathBuf, #[source] io::Error),
    /// Файл дорожки или манифест не открылся, не записался или не закрылся.
    #[error("ошибка записи в {0}: {1}")]
    File(PathBuf, #[source] io::Error),
}

/// Куда пишется дорожка: обычный файл или, в тестах, писатель, который отказывает.
trait Sink: Write + Seek {
    /// Оставляет только первые `len` байт.
    fn truncate_to(&mut self, len: u64) -> io::Result<()>;
}

impl Sink for File {
    fn truncate_to(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }
}

/// Открытый файл дорожки: заголовок уже записан, данные добавляются в конец.
#[derive(Debug)]
struct WavFile<S: Sink = File> {
    file: BufWriter<S>,
    /// Сколько отсчётов записано, не считая заголовка.
    samples: u64,
}

impl WavFile<File> {
    fn create(path: &Path) -> io::Result<Self> {
        Self::open(File::create(path)?)
    }
}

impl<S: Sink> WavFile<S> {
    fn open(sink: S) -> io::Result<Self> {
        let mut file = BufWriter::new(sink);
        file.write_all(&wav_header(SAMPLE_RATE, 0))?;
        // Заголовок сразу уходит на диск: файл остаётся читаемым, даже если запись оборвётся тут же.
        file.flush()?;
        Ok(Self { file, samples: 0 })
    }

    fn append(&mut self, samples: &[i16]) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(samples.len() * 2);
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        self.file.write_all(&bytes)?;
        self.samples += samples.len() as u64;
        Ok(())
    }

    /// Дописывает тишину, пока в файле меньше `samples` отсчётов.
    fn pad_to(&mut self, samples: u64) -> io::Result<()> {
        while self.samples < samples {
            let missing = ((samples - self.samples) * 2) as usize;
            let chunk = missing.min(SILENCE.len());
            self.file.write_all(&SILENCE[..chunk])?;
            self.samples += (chunk / 2) as u64;
        }
        Ok(())
    }

    /// Обрезает файл до `samples` отсчётов, если он длиннее.
    fn truncate(&mut self, samples: u64) -> io::Result<()> {
        if self.samples <= samples {
            return Ok(());
        }
        self.file.flush()?;
        self.file.get_mut().truncate_to(WAV_HEADER_BYTES + samples * 2)?;
        self.samples = samples;
        Ok(())
    }

    /// Записывает в заголовок размеры, соответствующие записанным данным.
    fn update_header(&mut self) -> io::Result<()> {
        match self.file.flush() {
            Ok(()) => self.patch_header(),
            // Данные не удалось дописать — например, диск полон. В заголовке должно остаться
            // то, что действительно на диске: иначе файл читается только до прошлой правки.
            Err(error) => {
                let written = self.file.get_mut().stream_position()?;
                self.samples = written.saturating_sub(WAV_HEADER_BYTES) / 2;
                self.patch_header()?;
                Err(error)
            }
        }
    }

    fn patch_header(&mut self) -> io::Result<()> {
        // Поле размера 32-битное. Дорожка занимает 346 МБ за час, запаса хватает на 12 часов.
        let data_bytes = u32::try_from(self.samples * 2).unwrap_or(u32::MAX);
        let file = self.file.get_mut();
        file.seek(SeekFrom::Start(4))?;
        file.write_all(&data_bytes.saturating_add(36).to_le_bytes())?;
        file.seek(SeekFrom::Start(40))?;
        file.write_all(&data_bytes.to_le_bytes())?;
        file.seek(SeekFrom::Start(WAV_HEADER_BYTES + self.samples * 2))?;
        Ok(())
    }
}

/// Заголовок WAV: RIFF, PCM 16 бит, моно, 44 байта.
fn wav_header(sample_rate: u32, data_bytes: u32) -> [u8; 44] {
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes());
    header[22..24].copy_from_slice(&1u16.to_le_bytes());
    header[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    header[28..32].copy_from_slice(&(sample_rate * 2).to_le_bytes());
    header[32..34].copy_from_slice(&2u16.to_le_bytes());
    header[34..36].copy_from_slice(&16u16.to_le_bytes());
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    header
}

/// Позиция на шкале записи в отсчётах.
fn samples_in(duration: Duration) -> u64 {
    duration.as_micros() as u64 * u64::from(SAMPLE_RATE) / 1_000_000
}

/// Файл одного появления участника в записи.
#[derive(Debug)]
struct Track {
    path: PathBuf,
    identity: String,
    /// Момент появления на шкале записи.
    joined: Duration,
    /// `None` после выхода участника.
    wav: Option<WavFile>,
}

impl Track {
    fn fail(&self, error: io::Error) -> RecordingError {
        RecordingError::File(self.path.clone(), error)
    }

    /// Где заканчивается файл на общей шкале записи.
    fn position(&self) -> u64 {
        samples_in(self.joined) + self.wav.as_ref().map_or(0, |wav| wav.samples)
    }

    /// Дополняет файл тишиной до момента `now`, если он отстал больше чем на `MAX_LAG`.
    fn catch_up(&mut self, now: Duration) -> Result<(), RecordingError> {
        let end = samples_in(now);
        if end.saturating_sub(self.position()) <= samples_in(MAX_LAG) {
            return Ok(());
        }
        let Some(wav) = &mut self.wav else {
            return Ok(());
        };
        let padded = wav.pad_to(end - samples_in(self.joined));
        padded.map_err(|error| self.fail(error))
    }

    /// Заканчивает файл моментом `now`: дополняет тишиной до него и обновляет заголовок.
    /// С `cut_tail` записанное после `now` обрезается — так кончается файл вышедшего участника.
    fn close(&mut self, now: Duration, cut_tail: bool) -> Result<(), RecordingError> {
        let end = samples_in(now.saturating_sub(self.joined));
        let Some(mut wav) = self.wav.take() else {
            return Ok(());
        };
        // Заголовок обновляется и тогда, когда тишину дописать не удалось: например, диск полон.
        let padded = wav.pad_to(end);
        let cut = if cut_tail { wav.truncate(end) } else { Ok(()) };
        let header = wav.update_header();
        padded.and(cut).and(header).map_err(|error| self.fail(error))
    }

    /// Закрывает файл без тишины в конце: на переполненном диске её дописать не выйдет.
    fn close_short(&mut self) -> Result<(), RecordingError> {
        let Some(mut wav) = self.wav.take() else {
            return Ok(());
        };
        wav.update_header().map_err(|error| self.fail(error))
    }
}

/// Идущая запись: папка с файлами дорожек и манифестом.
#[derive(Debug)]
pub struct Recording {
    folder: PathBuf,
    started_at: SystemTime,
    manifest: Manifest,
    /// В том же порядке, что и `manifest.participants`.
    tracks: Vec<Track>,
    /// Момент следующего обновления заголовков и манифеста.
    next_refresh: Duration,
}

impl Recording {
    /// Создаёт в `parent` новую папку `<дата время> <title>` и пишет манифест
    /// со статусом `recording`. `title` — имя сервера: оно даёт папке понятное название.
    /// `room` — техническое имя комнаты LiveKit, оно попадает только в манифест.
    /// Время на шкале записи отсчитывается от `started_at`.
    pub fn start(parent: &Path, title: &str, room: &str, started_at: SystemTime) -> Result<Self, RecordingError> {
        let free = free_space(parent).map_err(|error| RecordingError::Folder(parent.to_path_buf(), error))?;
        check_free_space(free)?;
        let folder = fresh_folder(parent, title, started_at)?;
        fs::create_dir_all(&folder).map_err(|error| RecordingError::Folder(folder.clone(), error))?;
        let recording = Self {
            folder,
            started_at,
            manifest: Manifest {
                format_version: 1,
                room: room.to_string(),
                status: Status::Recording,
                interrupted_reason: None,
                started_at: rfc3339(started_at),
                ended_at: None,
                audio: AudioFormat { format: "wav", sample_rate: SAMPLE_RATE, channels: 1, bits: 16 },
                participants: Vec::new(),
            },
            tracks: Vec::new(),
            next_refresh: REFRESH_PERIOD,
        };
        recording.write_manifest()?;
        Ok(recording)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Заводит файл участника. Для того, кто уже есть в записи, ничего не меняет;
    /// вернувшийся после выхода получает новый файл и новую запись в манифесте.
    pub fn participant_joined(
        &mut self,
        identity: &str,
        name: &str,
        now: Duration,
    ) -> Result<(), RecordingError> {
        if self.live_index(identity).is_some() {
            return Ok(());
        }
        let file = format!("{:02}_{}.wav", self.tracks.len() + 1, safe_file_name(name));
        let path = self.folder.join(&file);
        let wav = WavFile::create(&path).map_err(|error| RecordingError::File(path.clone(), error))?;
        self.tracks.push(Track {
            path,
            identity: identity.to_string(),
            joined: now,
            wav: Some(wav),
        });
        self.manifest.participants.push(Participant {
            file,
            name: name.to_string(),
            identity: identity.to_string(),
            joined_at: rfc3339(self.started_at + now),
            left_at: None,
        });
        self.write_manifest()
    }

    /// Заканчивает файл участника моментом `now`. Кадры после этого пропускаются.
    pub fn participant_left(&mut self, identity: &str, now: Duration) -> Result<(), RecordingError> {
        let Some(index) = self.live_index(identity) else {
            return Ok(());
        };
        // Момент выхода попадает в манифест и тогда, когда закрыть файл не удалось: запись
        // прервётся, а выход участника останется отмеченным.
        self.manifest.participants[index].left_at = Some(rfc3339(self.started_at + now));
        // Файл заканчивается моментом выхода: кадры, пришедшие позже, в него не попадают.
        self.tracks[index].close(now, true)?;
        self.write_manifest()
    }

    /// Дописывает кадр дорожки участника, 48 кГц, моно. Кадры вышедшего или незнакомого
    /// участника пропускаются.
    pub fn write(&mut self, identity: &str, samples: &[i16], now: Duration) -> Result<(), RecordingError> {
        let Some(index) = self.live_index(identity) else {
            return Ok(());
        };
        self.tracks[index].catch_up(now)?;
        let track = &mut self.tracks[index];
        let result = track.wav.as_mut().expect("живая дорожка держит открытый файл").append(samples);
        result.map_err(|error| track.fail(error))
    }

    /// Сверяет дорожки со временем: отставшие больше чем на `MAX_LAG` дополняет тишиной.
    /// Раз в `REFRESH_PERIOD` обновляет заголовки WAV и манифест.
    pub fn tick(&mut self, now: Duration) -> Result<(), RecordingError> {
        for track in &mut self.tracks {
            track.catch_up(now)?;
        }
        if now >= self.next_refresh {
            self.next_refresh = now + REFRESH_PERIOD;
            self.refresh()?;
        }
        Ok(())
    }

    /// Закрывает запись: живые дорожки дописываются тишиной до `now`, в манифест — итог.
    /// Записанный звук не обрезается.
    pub fn finish(
        mut self,
        now: Duration,
        status: Status,
        reason: Option<InterruptReason>,
    ) -> Result<(), RecordingError> {
        let tracks = self.close_tracks(|track| track.close(now, false));
        self.manifest.status = status;
        self.manifest.interrupted_reason = reason;
        self.manifest.ended_at = Some(rfc3339(self.started_at + now));
        self.write_manifest().and(tracks)
    }

    /// Закрывает запись после ошибки. Тишина в конец не дописывается, а манифест
    /// перезаписывается на месте: на переполненном диске для временного файла может не найтись места.
    pub fn interrupt(mut self, now: Duration, reason: InterruptReason) -> Result<(), RecordingError> {
        let tracks = self.close_tracks(|track| track.close_short());
        self.manifest.status = Status::Interrupted;
        self.manifest.interrupted_reason = Some(reason);
        self.manifest.ended_at = Some(rfc3339(self.started_at + now));
        let path = self.manifest_path();
        let text = manifest_text(&self.manifest).map_err(|error| RecordingError::File(path.clone(), error))?;
        overwrite_in_place(&path, &text).map_err(|error| RecordingError::File(path, error)).and(tracks)
    }

    /// Выталкивает буферы файлов на диск: тестам нужно читать файлы до обновления заголовков.
    #[cfg(test)]
    fn flush(&mut self) {
        for track in &mut self.tracks {
            if let Some(wav) = &mut track.wav {
                wav.file.flush().unwrap();
            }
        }
    }

    /// Номер живой дорожки участника: он в комнате и файл открыт.
    fn live_index(&self, identity: &str) -> Option<usize> {
        self.tracks.iter().position(|track| track.identity == identity && track.wav.is_some())
    }

    /// Закрывает все живые дорожки; возвращается первая ошибка, остальные не мешают закрыть файлы.
    fn close_tracks(&mut self, close: impl Fn(&mut Track) -> Result<(), RecordingError>) -> Result<(), RecordingError> {
        let mut first_error = None;
        for track in &mut self.tracks {
            first_error = first_error.or(close(track).err());
        }
        first_error.map_or(Ok(()), Err)
    }

    fn refresh(&mut self) -> Result<(), RecordingError> {
        for track in &mut self.tracks {
            let Some(wav) = &mut track.wav else {
                continue;
            };
            let result = wav.update_header();
            result.map_err(|error| track.fail(error))?;
        }
        self.write_manifest()
    }

    fn manifest_path(&self) -> PathBuf {
        self.folder.join(MANIFEST_FILE)
    }

    fn write_manifest(&self) -> Result<(), RecordingError> {
        let path = self.manifest_path();
        let text = manifest_text(&self.manifest).map_err(|error| RecordingError::File(path.clone(), error))?;
        replace_file(&path, &text).map_err(|error| RecordingError::File(path, error))
    }
}

/// Текст `manifest.json` с отступами.
fn manifest_text(manifest: &Manifest) -> io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(manifest).map_err(io::Error::other)
}

/// Время UTC в манифесте: `2026-11-23T12:00:00Z`.
fn rfc3339(at: SystemTime) -> String {
    humantime::format_rfc3339_seconds(at).to_string()
}

/// Проверяет, что на диске хватит места для начала записи.
pub fn check_free_space(free: u64) -> Result<(), RecordingError> {
    if free < MIN_FREE_BYTES {
        Err(RecordingError::NotEnoughSpace(free))
    } else {
        Ok(())
    }
}

/// Сколько байт доступно пользователю на диске, где лежит `path` или его ближайший существующий предок.
fn free_space(path: &Path) -> io::Result<u64> {
    let mut existing = path;
    while !existing.exists() {
        existing = existing
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "у пути нет существующей части"))?;
    }
    fs2::available_space(existing)
}

/// Папка новой записи: `<дата время> <имя сервера>`; если такая уже есть — с номером в скобках.
fn fresh_folder(parent: &Path, title: &str, started_at: SystemTime) -> Result<PathBuf, RecordingError> {
    let base = folder_name(title, &chrono::DateTime::<chrono::Local>::from(started_at));
    (1..=1_000)
        .map(|attempt| parent.join(if attempt == 1 { base.clone() } else { format!("{base} ({attempt})") }))
        .find(|candidate| !candidate.exists())
        .ok_or_else(|| {
            RecordingError::Folder(
                parent.join(&base),
                io::Error::new(io::ErrorKind::AlreadyExists, "тысяча записей в одну минуту"),
            )
        })
}

/// Имя папки записи по местному времени: `ГГГГ-ММ-ДД ЧЧ.ММ <имя сервера>`.
pub fn folder_name<Tz: chrono::TimeZone>(title: &str, at: &DateTime<Tz>) -> String
where
    Tz::Offset: std::fmt::Display,
{
    format!("{} {}", at.format("%Y-%m-%d %H.%M"), safe_file_name(title))
}

/// Имя участника или сервера как имя файла: символы, недопустимые в пути, заменяются на `_`.
pub fn safe_file_name(name: &str) -> String {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
        "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let cleaned: String = name
        .chars()
        .map(|character| {
            if matches!(character, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || character.is_control() {
                '_'
            } else {
                character
            }
        })
        .collect();
    // Windows не различает регистр в зарезервированных именах и не сохраняет точки в конце.
    let cleaned = cleaned.trim().trim_end_matches('.');
    if cleaned.is_empty() {
        return "Участник".to_string();
    }
    let stem = cleaned.split('.').next().unwrap_or_default();
    if RESERVED.iter().any(|reserved| reserved.eq_ignore_ascii_case(stem)) {
        return format!("_{cleaned}");
    }
    cleaned.to_string()
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicUsize, Ordering},
    };

    use serde_json::json;

    use super::*;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// Своё имя на тест: тесты идут параллельно.
    fn temp_path() -> PathBuf {
        let unique = format!("kiotalk-recording-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        std::env::temp_dir().join(unique)
    }

    /// Каталог, который не нужно удалять руками.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = temp_path();
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Начало записи в тестах: 2026-11-23T12:00:00Z.
    fn started() -> SystemTime {
        humantime::parse_rfc3339("2026-11-23T12:00:00Z").unwrap()
    }

    fn millis(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn read(path: &Path) -> Vec<u8> {
        fs::read(path).unwrap()
    }

    /// Данные дорожки без заголовка.
    fn data(path: &Path) -> Vec<u8> {
        read(path)[44..].to_vec()
    }

    /// Размер данных из заголовка WAV.
    fn data_size(path: &Path) -> u32 {
        u32::from_le_bytes(read(path)[40..44].try_into().unwrap())
    }

    /// Путь к файлу дорожки номер `index` (с нуля).
    fn track_path(recording: &Recording, index: usize) -> PathBuf {
        recording.folder().join(&recording.manifest().participants[index].file)
    }

    /// Данные дорожки без заголовка; перед чтением буферы выталкиваются на диск.
    fn flushed_data(recording: &mut Recording, index: usize) -> Vec<u8> {
        recording.flush();
        data(&track_path(recording, index))
    }

    fn is_silence(bytes: &[u8]) -> bool {
        bytes.iter().all(|byte| *byte == 0)
    }

    fn manifest_of(recording: &Recording) -> serde_json::Value {
        serde_json::from_slice(&read(&recording.folder().join(MANIFEST_FILE))).unwrap()
    }

    #[test]
    fn header_describes_mono_16_bit_48_khz() {
        let expected: [u8; 44] = [
            b'R', b'I', b'F', b'F', 36, 0, 0, 0, b'W', b'A', b'V', b'E', b'f', b'm', b't', b' ', //
            16, 0, 0, 0, 1, 0, 1, 0, 0x80, 0xBB, 0, 0, 0, 0x77, 0x01, 0, 2, 0, 16, 0, //
            b'd', b'a', b't', b'a', 0, 0, 0, 0,
        ];
        assert_eq!(wav_header(SAMPLE_RATE, 0), expected);
    }

    /// Диск, на который помещается `capacity` байт; дальше — «нет места».
    #[derive(Debug)]
    struct SmallDisk {
        bytes: std::io::Cursor<Vec<u8>>,
        capacity: usize,
    }

    impl SmallDisk {
        fn new(capacity: usize) -> Self {
            Self { bytes: std::io::Cursor::new(Vec::new()), capacity }
        }

        fn contents(&self) -> Vec<u8> {
            self.bytes.get_ref().clone()
        }
    }

    impl Write for SmallDisk {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let accepted = buf.len().min(self.capacity.saturating_sub(self.bytes.position() as usize));
            if accepted == 0 {
                // Windows: ERROR_DISK_FULL; Unix: ENOSPC.
                #[cfg(windows)]
                return Err(io::Error::from_raw_os_error(112));
                #[cfg(not(windows))]
                return Err(io::Error::from_raw_os_error(28));
            }
            self.bytes.write(&buf[..accepted])
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for SmallDisk {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.bytes.seek(position)
        }
    }

    impl Sink for SmallDisk {
        fn truncate_to(&mut self, len: u64) -> io::Result<()> {
            self.bytes.get_mut().truncate(len as usize);
            if self.bytes.position() > len {
                self.bytes.set_position(len);
            }
            Ok(())
        }
    }

    #[test]
    fn full_disk_leaves_header_matching_what_reached_the_disk() {
        // Заголовок и 1000 байт под данные; порции звука по 960 байт в буфере писателя.
        let mut wav = WavFile::open(SmallDisk::new(WAV_HEADER_BYTES as usize + 1_000)).unwrap();
        for _ in 0..3 {
            let _ = wav.append(&[7; 480]);
        }
        let error = wav.update_header().unwrap_err();
        assert_eq!(InterruptReason::of(&error), InterruptReason::DiskFull, "ошибка записи не проглочена");
        assert_eq!(wav.samples, 500);
        let bytes = wav.file.get_ref().contents();
        assert_eq!(bytes.len(), WAV_HEADER_BYTES as usize + 1_000);
        assert_eq!(&bytes[40..44], &1_000u32.to_le_bytes(), "в заголовке то, что есть на диске");
    }

    #[test]
    fn samples_are_written_as_little_endian_int16() {
        let dir = TempDir::new();
        let path = dir.path().join("01.wav");
        let mut wav = WavFile::create(&path).unwrap();
        assert_eq!(read(&path).len(), 44, "заголовок уже на диске");
        wav.append(&[1, -1, 256]).unwrap();
        drop(wav);
        assert_eq!(read(&path)[44..], [1, 0, 0xFF, 0xFF, 0, 1]);
    }

    #[test]
    fn header_is_updated_and_writing_continues_at_the_end() {
        let dir = TempDir::new();
        let path = dir.path().join("01.wav");
        let mut wav = WavFile::create(&path).unwrap();
        assert_eq!(data_size(&path), 0);
        wav.append(&[7; 480]).unwrap();
        wav.update_header().unwrap();
        assert_eq!(data_size(&path), 960);
        assert_eq!(&read(&path)[4..8], &996u32.to_le_bytes());
        wav.append(&[9; 480]).unwrap();
        wav.update_header().unwrap();
        let bytes = read(&path);
        assert_eq!(data_size(&path), 1920);
        assert_eq!(bytes.len(), 44 + 1920);
        assert!(bytes[44..44 + 960].chunks(2).all(|pair| pair == [7, 0]));
        assert!(bytes[44 + 960..].chunks(2).all(|pair| pair == [9, 0]));
    }

    #[test]
    fn padding_fills_with_silence() {
        let dir = TempDir::new();
        let path = dir.path().join("01.wav");
        let mut wav = WavFile::create(&path).unwrap();
        // Больше одного куска тишины: кусок — 100 мс, здесь 520 мс.
        wav.pad_to(25_000).unwrap();
        wav.file.flush().unwrap();
        assert_eq!(data(&path).len(), 50_000);
        assert!(is_silence(&data(&path)));
        assert_eq!(wav.samples, 25_000);
        wav.pad_to(10_000).unwrap();
        assert_eq!(wav.samples, 25_000);
    }

    #[test]
    fn truncate_cuts_the_tail_and_writing_continues_at_the_end() {
        let dir = TempDir::new();
        let path = dir.path().join("01.wav");
        let mut wav = WavFile::create(&path).unwrap();
        wav.append(&[7; 1000]).unwrap();
        wav.truncate(400).unwrap();
        wav.truncate(9_000).unwrap();
        wav.update_header().unwrap();
        wav.append(&[5; 10]).unwrap();
        wav.update_header().unwrap();
        let bytes = read(&path);
        assert_eq!(bytes.len(), 44 + 820);
        assert_eq!(&bytes[44 + 800..], &[5u8, 0].repeat(10));
    }

    #[test]
    fn start_creates_folder_and_manifest() {
        let dir = TempDir::new();
        let recording = Recording::start(dir.path(), "Штаб", "aB3xYzQwEr12", started()).unwrap();
        assert!(recording.folder().starts_with(dir.path()) && recording.folder().is_dir());
        assert_eq!(
            manifest_of(&recording),
            json!({
                "format_version": 1,
                "room": "aB3xYzQwEr12",
                "status": "recording",
                "interrupted_reason": null,
                "started_at": "2026-11-23T12:00:00Z",
                "ended_at": null,
                "audio": { "format": "wav", "sample_rate": 48000, "channels": 1, "bits": 16 },
                "participants": []
            })
        );
    }

    #[test]
    fn recording_needs_two_hundred_megabytes_free() {
        assert_eq!(MIN_FREE_BYTES, 200 * 1024 * 1024);
        let short = check_free_space(MIN_FREE_BYTES - 1);
        assert!(matches!(short, Err(RecordingError::NotEnoughSpace(free)) if free == MIN_FREE_BYTES - 1));
        assert_eq!(check_free_space(MIN_FREE_BYTES).map_err(|error| error.to_string()), Ok(()));
        let text = RecordingError::NotEnoughSpace(MIN_FREE_BYTES - 1).to_string();
        assert_eq!(text, "на диске свободно 199 МБ, нужно не меньше 200 МБ");
    }

    #[test]
    fn participants_are_numbered_in_order_of_joining() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("me", "Я", millis(0)).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        recording.participant_joined("b", "Борис", millis(30_000)).unwrap();
        let manifest = manifest_of(&recording);
        assert_eq!(
            manifest["participants"],
            json!([
                {
                    "file": "01_Я.wav",
                    "name": "Я",
                    "identity": "me",
                    "joined_at": "2026-11-23T12:00:00Z",
                    "left_at": null
                },
                {
                    "file": "02_Анна.wav",
                    "name": "Анна",
                    "identity": "a",
                    "joined_at": "2026-11-23T12:00:00Z",
                    "left_at": null
                },
                {
                    "file": "03_Борис.wav",
                    "name": "Борис",
                    "identity": "b",
                    "joined_at": "2026-11-23T12:00:30Z",
                    "left_at": null
                }
            ])
        );
        for index in 0..3 {
            assert_eq!(&read(&track_path(&recording, index))[..4], b"RIFF", "файл {index}");
        }
    }

    #[test]
    fn returning_participant_gets_a_new_file() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        recording.participant_left("a", millis(10_000)).unwrap();
        recording.participant_joined("a", "Анна", millis(20_000)).unwrap();
        recording.participant_joined("a", "Анна", millis(25_000)).unwrap();
        let manifest = manifest_of(&recording);
        assert_eq!(
            manifest["participants"],
            json!([
                {
                    "file": "01_Анна.wav",
                    "name": "Анна",
                    "identity": "a",
                    "joined_at": "2026-11-23T12:00:00Z",
                    "left_at": "2026-11-23T12:00:10Z"
                },
                {
                    "file": "02_Анна.wav",
                    "name": "Анна",
                    "identity": "a",
                    "joined_at": "2026-11-23T12:00:20Z",
                    "left_at": null
                }
            ])
        );
    }

    #[test]
    fn frames_of_unknown_or_left_participant_are_skipped() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.write("nobody", &[7; 480], millis(0)).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        recording.participant_left("a", millis(10_000)).unwrap();
        recording.write("a", &[7; 480], millis(10_010)).unwrap();
        recording.participant_left("a", millis(20_000)).unwrap();
        recording.participant_left("nobody", millis(20_000)).unwrap();
        let written = flushed_data(&mut recording, 0);
        assert_eq!(written.len(), 2 * 480_000, "файл — десять секунд тишины до выхода");
        assert!(is_silence(&written));
        assert_eq!(recording.manifest().participants[0].left_at.as_deref(), Some("2026-11-23T12:00:10Z"));
    }

    #[test]
    fn track_lagging_more_than_hundred_milliseconds_is_padded_with_silence() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        recording.write("a", &[7; 480], millis(10)).unwrap();
        recording.tick(millis(110)).unwrap();
        assert_eq!(flushed_data(&mut recording, 0).len(), 960, "отставание ровно 100 мс — в допуске");
        recording.tick(millis(150)).unwrap();
        let written = flushed_data(&mut recording, 0);
        assert_eq!(written.len(), 2 * 7200, "дорожка дополена до 150 мс");
        assert!(is_silence(&written[960..]));
        // Опоздавший кадр дописывается после тишины.
        recording.write("a", &[5; 480], millis(160)).unwrap();
        let written = flushed_data(&mut recording, 0);
        assert_eq!(written.len(), 2 * 7680);
        assert!(written[2 * 7200..].chunks(2).all(|pair| pair == [5, 0]));
    }

    #[test]
    fn left_participant_file_ends_at_leave_moment() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        recording.write("a", &[7; 480], millis(10)).unwrap();
        let path = track_path(&recording, 0);
        recording.participant_left("a", millis(10_000)).unwrap();
        assert_eq!(data_size(&path), 2 * 480_000, "файл дописан тишиной до момента выхода");
        assert_eq!(data(&path).len(), 2 * 480_000);
        assert_eq!(manifest_of(&recording)["participants"][0]["left_at"], "2026-11-23T12:00:10Z");
    }

    #[test]
    fn tail_after_leave_moment_is_cut() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        // Кадры пришли раньше, чем время записи дошло до них.
        recording.write("a", &[7; 9600], millis(0)).unwrap();
        let path = track_path(&recording, 0);
        recording.participant_left("a", millis(100)).unwrap();
        assert_eq!(data_size(&path), 9600, "в файле остались только 100 мс");
        assert_eq!(data(&path).len(), 9600);
    }

    #[test]
    fn finish_does_not_cut_audio_that_arrived_ahead_of_time() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        // Кадры пришли раньше, чем время записи дошло до них.
        recording.write("a", &[7; 9600], millis(0)).unwrap();
        let path = track_path(&recording, 0);
        recording.finish(millis(5), Status::Complete, None).unwrap();
        assert_eq!(data(&path).len(), 19_200, "все 200 мс звука на месте");
    }

    #[test]
    fn finish_pads_live_tracks_and_completes_manifest() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        recording.participant_joined("b", "Борис", millis(5_000)).unwrap();
        recording.write("a", &[7; 480], millis(0)).unwrap();
        let (anna, boris) = (track_path(&recording, 0), track_path(&recording, 1));
        let manifest_path = recording.folder().join(MANIFEST_FILE);
        recording.finish(millis(60_000), Status::Complete, None).unwrap();
        assert_eq!(data(&anna).len(), 2 * 2_880_000, "первая дорожка — до конца записи");
        assert_eq!(data(&boris).len(), 2 * 2_640_000, "вошедший на 5-й секунде — с этого момента");
        assert_eq!((data_size(&anna), data_size(&boris)), (2 * 2_880_000, 2 * 2_640_000));
        let manifest: serde_json::Value = serde_json::from_slice(&read(&manifest_path)).unwrap();
        assert_eq!(manifest["status"], "complete");
        assert_eq!(manifest["interrupted_reason"], serde_json::Value::Null);
        assert_eq!(manifest["ended_at"], "2026-11-23T12:01:00Z");
    }

    #[test]
    fn interrupt_keeps_files_short_and_names_the_reason() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        recording.write("a", &[7; 480], millis(0)).unwrap();
        let path = track_path(&recording, 0);
        let manifest_path = recording.manifest_path();
        recording.interrupt(millis(60_000), InterruptReason::DiskFull).unwrap();
        assert_eq!(data(&path).len(), 960, "тишина в конец не дописывалась");
        assert_eq!(data_size(&path), 960);
        let manifest: serde_json::Value = serde_json::from_slice(&read(&manifest_path)).unwrap();
        assert_eq!(manifest["status"], "interrupted");
        assert_eq!(manifest["interrupted_reason"], "disk_full");
        assert_eq!(manifest["ended_at"], "2026-11-23T12:01:00Z");
    }

    #[test]
    fn headers_and_manifest_are_refreshed_every_five_seconds() {
        let dir = TempDir::new();
        let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        recording.participant_joined("a", "Анна", millis(0)).unwrap();
        recording.write("a", &[7; 480], millis(0)).unwrap();
        let path = track_path(&recording, 0);
        recording.tick(millis(4_990)).unwrap();
        assert_eq!(data_size(&path), 0, "до пяти секунд заголовок не трогают");
        recording.tick(millis(5_000)).unwrap();
        // К этому моменту дописаны 4990 мс; последние 10 мс — в допуске, тишина за них не нужна.
        assert_eq!(data_size(&path), 2 * 239_520);
        recording.tick(millis(5_100)).unwrap();
        recording.participant_joined("b", "Борис", millis(5_100)).unwrap();
        assert_eq!(manifest_of(&recording)["participants"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn disk_full_is_told_from_other_write_errors() {
        #[cfg(windows)]
        let full = io::Error::from_raw_os_error(112);
        #[cfg(not(windows))]
        let full = io::Error::from_raw_os_error(28);
        assert_eq!(InterruptReason::of(&full), InterruptReason::DiskFull);
        assert_eq!(InterruptReason::of(&io::Error::other("отказано в доступе")), InterruptReason::WriteError);
    }

    #[test]
    fn unsafe_characters_are_replaced() {
        assert_eq!(safe_file_name("Анна/Петрова"), "Анна_Петрова");
        assert_eq!(safe_file_name("a<b>c:d\"e/f\\g|h?i*"), "a_b_c_d_e_f_g_h_i_");
        assert_eq!(safe_file_name("Ан\u{0}на"), "Ан_на");
        assert_eq!(safe_file_name(" Анна "), "Анна");
        assert_eq!(safe_file_name("Анна..."), "Анна");
    }

    #[test]
    fn name_without_allowed_characters_gets_a_default() {
        assert_eq!(safe_file_name(""), "Участник");
        assert_eq!(safe_file_name("  "), "Участник");
        assert_eq!(safe_file_name("..."), "Участник");
    }

    #[test]
    fn windows_reserved_names_get_a_prefix() {
        assert_eq!(safe_file_name("CON"), "_CON");
        assert_eq!(safe_file_name("con.txt"), "_con.txt");
        assert_eq!(safe_file_name("Lpt1"), "_Lpt1");
        assert_eq!(safe_file_name("console"), "console");
    }

    #[test]
    fn folder_name_has_local_time_and_clean_server_name() {
        let zone = chrono::FixedOffset::east_opt(3 * 3600).unwrap();
        let utc = chrono::DateTime::parse_from_rfc3339("2026-11-23T09:05:00Z").unwrap();
        assert_eq!(folder_name("Штаб/команда", &utc.with_timezone(&zone)), "2026-11-23 12.05 Штаб_команда");
    }

    #[test]
    fn folder_is_named_after_the_server_and_manifest_after_the_livekit_room() {
        let dir = TempDir::new();
        let recording = Recording::start(dir.path(), "Штаб", "Ab3xYzQwEr12-default", started()).unwrap();
        let name = recording.folder().file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(" Штаб"), "папка — по имени сервера: {name}");
        assert!(!name.contains("default"), "технического имени комнаты в папке нет: {name}");
        assert_eq!(recording.manifest().room, "Ab3xYzQwEr12-default", "в манифесте — техническое имя");
    }

    #[test]
    fn second_recording_in_the_same_minute_gets_a_number() {
        let dir = TempDir::new();
        let first = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        let second = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
        let name = |recording: &Recording| recording.folder().file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(&second), format!("{} (2)", name(&first)));
    }
}

#[cfg(test)]
mod proptests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// Заголовок WAV читается в то же, что в него записано: магия, PCM, моно, размеры.
        #[test]
        fn wav_header_roundtrips_fields(rate in 1u32..=u32::MAX / 2, data_bytes in 0u32..=u32::MAX - 36) {
            let header = wav_header(rate, data_bytes);
            prop_assert_eq!(&header[0..4], b"RIFF");
            prop_assert_eq!(&header[8..12], b"WAVE");
            prop_assert_eq!(&header[12..16], b"fmt ");
            prop_assert_eq!(u32::from_le_bytes(header[16..20].try_into().unwrap()), 16);
            prop_assert_eq!(u16::from_le_bytes(header[20..22].try_into().unwrap()), 1, "PCM");
            prop_assert_eq!(u16::from_le_bytes(header[22..24].try_into().unwrap()), 1, "моно");
            prop_assert_eq!(u32::from_le_bytes(header[24..28].try_into().unwrap()), rate);
            prop_assert_eq!(u32::from_le_bytes(header[28..32].try_into().unwrap()), rate * 2);
            prop_assert_eq!(u16::from_le_bytes(header[32..34].try_into().unwrap()), 2, "block align");
            prop_assert_eq!(u16::from_le_bytes(header[34..36].try_into().unwrap()), 16, "бит на отсчёт");
            prop_assert_eq!(&header[36..40], b"data");
            prop_assert_eq!(u32::from_le_bytes(header[40..44].try_into().unwrap()), data_bytes);
            prop_assert_eq!(u32::from_le_bytes(header[4..8].try_into().unwrap()), data_bytes + 36);
        }

        /// Имя файла безопасно при любом входе: непустое, без запрещённых символов
        /// и управляющих, без хвостовых точек.
        #[test]
        fn safe_file_name_is_always_a_valid_file_name(name in any::<String>()) {
            let safe = safe_file_name(&name);
            prop_assert!(!safe.is_empty(), "пустое имя заменяется на «Участник»");
            prop_assert!(
                !safe.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control()),
                "запрещённые символы не остались: {safe:?}"
            );
            prop_assert!(!safe.ends_with('.'), "хвостовые точки Windows не сохраняет: {safe:?}");
        }

        /// Зарезервированные имена Windows экранируются подчёркиванием в начале.
        #[test]
        fn reserved_names_are_escaped(reserved in proptest::sample::subsequence(
            vec!["CON", "PRN", "AUX", "NUL", "COM1", "COM4", "LPT1", "LPT7"],
            1..=4,
        )) {
            for name in reserved {
                prop_assert!(safe_file_name(name).starts_with('_'), "{name} экранируется");
            }
        }
    }
}

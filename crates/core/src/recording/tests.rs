//! Тесты записи: WAV-заголовок, папки, манифест, дорожки; property-тесты —
//! в `proptests`.

use std::io::{Seek, SeekFrom, Write};

use super::folder::{folder_name, safe_file_name};
use super::wav::{Sink, WAV_HEADER_BYTES, wav_header};
use super::*;

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use serde_json::json;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// Своё имя на тест: тесты идут параллельно.
fn temp_path() -> PathBuf {
    let unique = format!(
        "kiotalk-recording-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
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
    bytes: io::Cursor<Vec<u8>>,
    capacity: usize,
}

impl SmallDisk {
    fn new(capacity: usize) -> Self {
        Self {
            bytes: io::Cursor::new(Vec::new()),
            capacity,
        }
    }

    fn contents(&self) -> Vec<u8> {
        self.bytes.get_ref().clone()
    }
}

impl Write for SmallDisk {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "позиция курсора — объём уже записанного в тестовый диск, заведомо \
                      меньше `usize`"
        )]
        let written = self.bytes.position() as usize;
        let accepted = buf.len().min(self.capacity.saturating_sub(written));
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
        #[expect(
            clippy::cast_possible_truncation,
            reason = "тестовый диск — `Cursor` над `Vec`: его длины заведомо помещаются в `usize`"
        )]
        let byte_len = len as usize;
        self.bytes.get_mut().truncate(byte_len);
        if self.bytes.position() > len {
            self.bytes.set_position(len);
        }
        Ok(())
    }
}

#[test]
#[expect(
    clippy::cast_possible_truncation,
    reason = "`WAV_HEADER_BYTES` — константа 44 байта, в `usize` помещается всегда"
)]
fn full_disk_leaves_header_matching_what_reached_the_disk() {
    // Заголовок и 1000 байт под данные; порции звука по 960 байт в буфере писателя.
    let mut wav = WavFile::open(SmallDisk::new(WAV_HEADER_BYTES as usize + 1_000)).unwrap();
    for _ in 0..3 {
        let _ = wav.append(&[7; 480]);
    }
    let error = wav.update_header().unwrap_err();
    assert_eq!(
        InterruptReason::of(&error),
        InterruptReason::DiskFull,
        "ошибка записи не проглочена"
    );
    assert_eq!(wav.samples, 500);
    let bytes = wav.file.get_ref().contents();
    assert_eq!(bytes.len(), WAV_HEADER_BYTES as usize + 1_000);
    assert_eq!(
        &bytes[40..44],
        &1_000u32.to_le_bytes(),
        "в заголовке то, что есть на диске"
    );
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
            "format_version": 2,
            "recording_id": recording.manifest().recording_id,
            "duration_ms": 0,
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
    assert_eq!(
        check_free_space(MIN_FREE_BYTES).map_err(|error| error.to_string()),
        Ok(())
    );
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
                "file": "01_track.wav",
                "track_id": recording.manifest().participants[0].track_id,
                "offset_samples": 0,
                "sample_count": 0,
                "name": "Я",
                "identity": "me",
                "joined_at": "2026-11-23T12:00:00Z",
                "left_at": null
            },
            {
                "file": "02_track.wav",
                "track_id": recording.manifest().participants[1].track_id,
                "offset_samples": 0,
                "sample_count": 0,
                "name": "Анна",
                "identity": "a",
                "joined_at": "2026-11-23T12:00:00Z",
                "left_at": null
            },
            {
                "file": "03_track.wav",
                "track_id": recording.manifest().participants[2].track_id,
                "offset_samples": 1_440_000,
                "sample_count": 0,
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
    assert_ne!(
        recording.manifest().participants[0].track_id,
        recording.manifest().participants[1].track_id
    );
    let manifest = manifest_of(&recording);
    assert_eq!(
        manifest["participants"],
        json!([
            {
                "file": "01_track.wav",
                "track_id": recording.manifest().participants[0].track_id,
                "offset_samples": 0,
                "sample_count": 480_000,
                "name": "Анна",
                "identity": "a",
                "joined_at": "2026-11-23T12:00:00Z",
                "left_at": "2026-11-23T12:00:10Z"
            },
            {
                "file": "02_track.wav",
                "track_id": recording.manifest().participants[1].track_id,
                "offset_samples": 960_000,
                "sample_count": 0,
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
    assert_eq!(
        recording.manifest().participants[0].left_at.as_deref(),
        Some("2026-11-23T12:00:10Z")
    );
}

#[test]
fn track_lagging_more_than_hundred_milliseconds_is_padded_with_silence() {
    let dir = TempDir::new();
    let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
    recording.participant_joined("a", "Анна", millis(0)).unwrap();
    recording.write("a", &[7; 480], millis(10)).unwrap();
    recording.tick(millis(110)).unwrap();
    assert_eq!(
        flushed_data(&mut recording, 0).len(),
        960,
        "отставание ровно 100 мс — в допуске"
    );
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
    assert_eq!(
        manifest_of(&recording)["participants"][0]["left_at"],
        "2026-11-23T12:00:10Z"
    );
}

#[test]
fn tail_after_leave_moment_is_cut() {
    let dir = TempDir::new();
    let mut recording = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
    recording.participant_joined("a", "Анна", millis(0)).unwrap();
    // Кадры пришли раньше, чем время записи дошло до них.
    recording.write("a", &vec![7; 9600], millis(0)).unwrap();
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
    recording.write("a", &vec![7; 9600], millis(0)).unwrap();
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
    assert_eq!(
        data(&boris).len(),
        2 * 2_640_000,
        "вошедший на 5-й секунде — с этого момента"
    );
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
    assert_eq!(
        InterruptReason::of(&io::Error::other("отказано в доступе")),
        InterruptReason::WriteError
    );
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
    assert_eq!(
        folder_name("Штаб/команда", &utc.with_timezone(&zone)),
        "2026-11-23 12.05 Штаб_команда"
    );
}

#[test]
fn folder_is_named_after_the_server_and_manifest_after_the_livekit_room() {
    let dir = TempDir::new();
    let recording = Recording::start(dir.path(), "Штаб", "Ab3xYzQwEr12-default", started()).unwrap();
    let name = recording.folder().file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.ends_with(" Штаб"), "папка — по имени сервера: {name}");
    assert!(
        !name.contains("default"),
        "технического имени комнаты в папке нет: {name}"
    );
    assert_eq!(
        recording.manifest().room,
        "Ab3xYzQwEr12-default",
        "в манифесте — техническое имя"
    );
}

#[test]
fn second_recording_in_the_same_minute_gets_a_number() {
    let dir = TempDir::new();
    let first = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
    let second = Recording::start(dir.path(), "Штаб", "room1", started()).unwrap();
    let name = |recording: &Recording| recording.folder().file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(name(&second), format!("{} (2)", name(&first)));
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

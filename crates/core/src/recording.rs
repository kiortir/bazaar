//! Запись встречи: файл дорожки в WAV на участника (`wav`) и `manifest.json`
//! (`manifest`); свободное место и папка записи — `folder`.

pub mod folder;
pub mod legacy;
pub mod local;
pub mod manifest;
pub mod original;
pub mod seal;
pub mod wav;

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use crate::files::{overwrite_in_place, replace_file};
use crate::recording::folder::{check_free_space, free_space, fresh_folder};
use crate::recording::manifest::{AudioFormat, InterruptReason, Manifest, Participant, Status, manifest_text, rfc3339};
use crate::recording::wav::{Track, WavFile, samples_in};
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// Частота записи, Гц. Файл — WAV, PCM 16 бит, моно.
pub const SAMPLE_RATE: u32 = 48_000;
/// Столько байт должно быть свободно на диске, чтобы начать запись.
pub const MIN_FREE_BYTES: u64 = 200 * 1024 * 1024;

/// Так часто обновляются заголовки WAV и манифест.
pub const REFRESH_PERIOD: Duration = Duration::from_secs(5);

const MANIFEST_FILE: &str = "manifest.json";

pub(crate) const MEGABYTE: u64 = 1024 * 1024;

/// Ошибка записи: нет места на диске, не создалась папка, не записался файл.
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
    /// `room` — техническое имя комнаты `LiveKit`, оно попадает только в манифест.
    /// Время на шкале записи отсчитывается от `started_at`.
    ///
    /// # Errors
    ///
    /// Свободное место не узнать или папку не создать — `RecordingError::Folder`;
    /// свободно меньше `MIN_FREE_BYTES` — `RecordingError::NotEnoughSpace`;
    /// манифест не записался — `RecordingError::File`.
    pub fn start(parent: &Path, title: &str, room: &str, started_at: SystemTime) -> Result<Self, RecordingError> {
        let free = free_space(parent).map_err(|error| RecordingError::Folder(parent.to_path_buf(), error))?;
        check_free_space(free)?;
        let folder = fresh_folder(parent, title, started_at)?;
        fs::create_dir_all(parent).map_err(|error| RecordingError::Folder(parent.to_path_buf(), error))?;
        fs::create_dir(&folder).map_err(|error| RecordingError::Folder(folder.clone(), error))?;
        let recording = Self {
            folder,
            started_at,
            manifest: Manifest {
                format_version: 2,
                recording_id: Uuid::now_v7().to_string(),
                duration_ms: 0,
                room: room.to_string(),
                status: Status::Recording,
                interrupted_reason: None,
                started_at: rfc3339(started_at),
                ended_at: None,
                audio: AudioFormat {
                    format: "wav".to_string(),
                    sample_rate: SAMPLE_RATE,
                    channels: 1,
                    bits: 16,
                },
                participants: Vec::new(),
            },
            tracks: Vec::new(),
            next_refresh: REFRESH_PERIOD,
        };
        recording.write_manifest()?;
        Ok(recording)
    }

    #[must_use]
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Заводит файл участника. Для того, кто уже есть в записи, ничего не меняет;
    /// вернувшийся после выхода получает новый файл и новую запись в манифесте.
    ///
    /// # Errors
    ///
    /// Файл дорожки не создать — `RecordingError::File`; манифест не записать —
    /// `RecordingError::File`.
    pub fn participant_joined(&mut self, identity: &str, name: &str, now: Duration) -> Result<(), RecordingError> {
        if self.live_index(identity).is_some() {
            return Ok(());
        }
        // Имя файла v2 ограничено ASCII. Отображаемое имя хранится только в манифесте.
        let file = format!("{:02}_track.wav", self.tracks.len() + 1);
        let path = self.folder.join(&file);
        let wav = WavFile::create(&path).map_err(|error| RecordingError::File(path.clone(), error))?;
        self.tracks.push(Track {
            path,
            identity: identity.to_string(),
            joined: now,
            wav: Some(wav),
        });
        self.manifest.participants.push(Participant {
            track_id: Uuid::now_v7().to_string(),
            offset_samples: samples_in(now),
            sample_count: 0,
            file,
            name: if name.trim().is_empty() { identity } else { name }.to_string(),
            identity: identity.to_string(),
            joined_at: rfc3339(self.started_at + now),
            left_at: None,
        });
        self.write_manifest()
    }

    /// Заканчивает файл участника моментом `now`. Кадры после этого пропускаются.
    ///
    /// # Errors
    ///
    /// Файл дорожки не закрыть — `RecordingError::File`; манифест не записать —
    /// `RecordingError::File`.
    pub fn participant_left(&mut self, identity: &str, now: Duration) -> Result<(), RecordingError> {
        let Some(index) = self.live_index(identity) else {
            return Ok(());
        };
        // Момент выхода попадает в манифест и тогда, когда закрыть файл не удалось: запись
        // прервётся, а выход участника останется отмеченным.
        self.manifest.participants[index].left_at = Some(rfc3339(self.started_at + now));
        // Файл заканчивается моментом выхода: кадры, пришедшие позже, в него не попадают.
        self.manifest.participants[index].sample_count = self.tracks[index].close(now, true)?;
        self.write_manifest()
    }

    /// Дописывает кадр дорожки участника, 48 кГц, моно. Кадры вышедшего или незнакомого
    /// участника пропускаются.
    ///
    /// # Errors
    ///
    /// Отставшая дорожка не дополнена тишиной или кадр не записался — `RecordingError::File`.
    ///
    /// # Panics
    ///
    /// Паникует на нарушении инварианта: у живой дорожки нет открытого файла — невозможно,
    /// `live_index` отбирает только дорожки с открытым файлом.
    pub fn write(&mut self, identity: &str, samples: &[i16], now: Duration) -> Result<(), RecordingError> {
        let Some(index) = self.live_index(identity) else {
            return Ok(());
        };
        // Последний кадр прежней подписки мог задержаться до повторного входа.
        if now < self.tracks[index].joined {
            return Ok(());
        }
        self.tracks[index].catch_up(now)?;
        let track = &mut self.tracks[index];
        #[expect(
            clippy::expect_used,
            reason = "инвариант `live_index`: живая дорожка держит открытый файл, `None` недостижим"
        )]
        let result = track
            .wav
            .as_mut()
            .expect("живая дорожка держит открытый файл")
            .append(samples);
        result.map_err(|error| track.fail(error))
    }

    /// Сверяет дорожки со временем: отставшие больше чем на `MAX_LAG` дополняет тишиной.
    /// Раз в `REFRESH_PERIOD` обновляет заголовки WAV и манифест.
    ///
    /// # Errors
    ///
    /// Отставшую дорожку не дополнить тишиной, заголовки WAV или манифест не обновить —
    /// `RecordingError::File`.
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
    ///
    /// # Errors
    ///
    /// Живую дорожку не закрыть или манифест не записать — `RecordingError::File`.
    pub fn finish(
        mut self,
        now: Duration,
        status: Status,
        reason: Option<InterruptReason>,
    ) -> Result<(), RecordingError> {
        let tracks = self.close_tracks(now, |track| track.close(now, false));
        self.manifest.status = status;
        self.manifest.interrupted_reason = reason;
        if let Err(error) = tracks {
            self.manifest.status = Status::Interrupted;
            self.manifest.interrupted_reason = Some(match &error {
                RecordingError::File(_, cause) => InterruptReason::of(cause),
                _ => InterruptReason::WriteError,
            });
            self.write_manifest()?;
            return Err(error);
        }
        if status != Status::Complete || reason.is_some() {
            return self.write_manifest();
        }
        seal::finish(&self.folder, &self.manifest)
    }

    /// Закрывает запись после ошибки. Тишина в конец не дописывается, а манифест
    /// перезаписывается на месте: на переполненном диске для временного файла может не найтись места.
    ///
    /// # Errors
    ///
    /// Дорожку не закрыть, манифест не сериализовать или не перезаписать на месте —
    /// `RecordingError::File`.
    pub fn interrupt(mut self, now: Duration, reason: InterruptReason) -> Result<(), RecordingError> {
        let tracks = self.close_tracks(now, Track::close_short);
        self.manifest.status = Status::Interrupted;
        self.manifest.interrupted_reason = Some(reason);
        let path = self.manifest_path();
        let text = manifest_text(&self.manifest).map_err(|error| RecordingError::File(path.clone(), error))?;
        overwrite_in_place(&path, &text)
            .map_err(|error| RecordingError::File(path, error))
            .and(tracks)
    }

    /// Выталкивает буферы файлов на диск: тестам нужно читать файлы до обновления заголовков.
    #[cfg(test)]
    fn flush(&mut self) {
        for track in &mut self.tracks {
            if let Some(wav) = &mut track.wav {
                io::Write::flush(&mut wav.file).unwrap();
            }
        }
    }

    /// Номер живой дорожки участника: он в комнате и файл открыт.
    fn live_index(&self, identity: &str) -> Option<usize> {
        self.tracks
            .iter()
            .position(|track| track.identity == identity && track.wav.is_some())
    }

    /// Закрывает все живые дорожки; возвращается первая ошибка, остальные не мешают закрыть файлы.
    fn close_tracks(
        &mut self,
        now: Duration,
        close: impl Fn(&mut Track) -> Result<u64, RecordingError>,
    ) -> Result<(), RecordingError> {
        let mut first_error = None;
        let mut end = samples_in(now);
        let stopped = rfc3339(self.started_at + now);
        for (track, participant) in self.tracks.iter_mut().zip(&mut self.manifest.participants) {
            if track.wav.is_some() {
                participant.left_at = Some(stopped.clone());
                match close(track) {
                    Ok(count) => participant.sample_count = count,
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
            // Последний полный кадр иногда опережает кнопку остановки. Он остаётся в файле.
            end = end.max(participant.offset_samples.saturating_add(participant.sample_count));
        }
        self.manifest.duration_ms = end.div_ceil(u64::from(SAMPLE_RATE) / 1000);
        self.manifest.ended_at = Some(stopped);
        first_error.map_or(Ok(()), Err)
    }

    fn refresh(&mut self) -> Result<(), RecordingError> {
        for (track, participant) in self.tracks.iter_mut().zip(&mut self.manifest.participants) {
            let Some(wav) = &mut track.wav else {
                continue;
            };
            let result = wav.update_header();
            participant.sample_count = wav.samples;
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

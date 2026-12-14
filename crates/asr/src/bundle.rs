//! Вход распознавания. Локальные дескрипторы не попадают в описание комплекта.

mod encode;
#[cfg(test)]
mod tests;
mod wire;

use std::{
    collections::HashSet,
    fs::File,
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use kiotalk_core::recording::{manifest::Manifest, seal};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const BLOCK_BYTES: usize = 1024 * 1024;
pub(crate) const MAX_SAMPLES: u64 = 48_000 * 60 * 60 * 2;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Track<A = File> {
    pub track_id: String,
    pub account_id: String,
    pub offset_samples: u64,
    pub sample_count: u64,
    pub bytes: u64,
    pub sha256: String,
    pub block_hashes: Vec<String>,
    #[serde(skip)]
    pub(crate) audio: A,
}

impl Track {
    /// Искусственная реплика из scripts/asr-probe.ps1 в формате FLAC 16 кГц.
    ///
    /// # Errors
    /// Не удалось открыть временный дескриптор или записать в него аудио.
    pub fn check_phrase() -> io::Result<Self> {
        let bytes = include_bytes!("bundle/check.flac");
        let mut audio = tempfile::tempfile()?;
        audio.write_all(bytes)?;
        audio.rewind()?;
        let (sha256, block_hashes) = hashes(&mut audio)?;
        Ok(Self {
            track_id: "check".into(),
            account_id: "local".into(),
            offset_samples: 0,
            sample_count: 107_432 * 3,
            bytes: audio.metadata()?.len(),
            sha256,
            block_hashes,
            audio,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(bound(serialize = "", deserialize = "A: Default"), deny_unknown_fields)]
pub struct Bundle<A = File> {
    pub format_version: u32,
    recording_id: String,
    duration_ms: u64,
    codec: String,
    pub tracks: Vec<Track<A>>,
}

fn hashes(file: &mut (impl Read + Seek)) -> io::Result<(String, Vec<String>)> {
    let mut hasher = Sha256::new();
    let mut blocks = Vec::new();
    let mut buf = vec![0; BLOCK_BYTES];
    let mut left = file.seek(SeekFrom::End(0))?;
    file.rewind()?;
    while left > 0 {
        let count = usize::try_from(left.min(BLOCK_BYTES as u64)).map_err(io::Error::other)?;
        file.read_exact(&mut buf[..count])?;
        hasher.update(&buf[..count]);
        blocks.push(format!("{:x}", Sha256::digest(&buf[..count])));
        left -= count as u64;
    }
    file.rewind()?;
    Ok((format!("{:x}", hasher.finalize()), blocks))
}

impl<A> Bundle<A> {
    /// Проверяет привязку задания к той же записи и составу дорожек перед запуском.
    #[must_use]
    pub fn matches(&self, manifest: &Manifest) -> bool {
        self.recording_id == manifest.recording_id
            && self.duration_ms == manifest.duration_ms
            && self.tracks.len() == manifest.participants.len()
            && manifest.participants.iter().all(|p| {
                self.tracks
                    .binary_search_by(|track| track.track_id.cmp(&p.track_id))
                    .is_ok_and(|i| {
                        let track = &self.tracks[i];
                        track.account_id == p.identity
                            && track.offset_samples == p.offset_samples
                            && track.sample_count == p.sample_count
                    })
            })
    }

    fn build<B: Read + Write + Seek>(
        folder: &Path,
        accounts: &HashSet<String>,
        cancel: &AtomicBool,
        buffer: impl Fn(u64) -> io::Result<B>,
        finish: impl Fn(B) -> A,
    ) -> io::Result<(Manifest, Self)> {
        check_cancel(cancel)?;
        let manifest = seal::open(folder)?;
        Self::encode_tracks(
            manifest,
            accounts,
            cancel,
            |name| seal::open_pcm(&folder.join(name)),
            buffer,
            finish,
        )
    }

    fn encode_tracks<B: Read + Write + Seek>(
        manifest: Manifest,
        accounts: &HashSet<String>,
        cancel: &AtomicBool,
        mut open: impl FnMut(&str) -> io::Result<(File, u64)>,
        buffer: impl Fn(u64) -> io::Result<B>,
        finish: impl Fn(B) -> A,
    ) -> io::Result<(Manifest, Self)> {
        if manifest
            .participants
            .iter()
            .any(|p| !accounts.contains(&p.identity) || p.sample_count > MAX_SAMPLES)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut tracks = Vec::with_capacity(manifest.participants.len());
        for track in &manifest.participants {
            check_cancel(cancel)?;
            let (input, count) = open(&track.file)?;
            if count != track.sample_count {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let mut audio = buffer(count)?;
            encode::flac(&mut BufReader::new(input), count, &mut audio, cancel)?;
            let bytes = audio.seek(SeekFrom::End(0))?;
            let (sha256, block_hashes) = hashes(&mut audio)?;
            tracks.push(Track {
                track_id: track.track_id.clone(),
                account_id: track.identity.clone(),
                offset_samples: track.offset_samples,
                sample_count: count,
                bytes,
                sha256,
                block_hashes,
                audio: finish(audio),
            });
        }
        tracks.sort_unstable_by(|a, b| a.track_id.cmp(&b.track_id));
        let bundle = Self {
            format_version: 1,
            recording_id: manifest.recording_id.clone(),
            duration_ms: manifest.duration_ms,
            codec: "flac_s16_mono_16000".into(),
            tracks,
        };
        Ok((manifest, bundle))
    }

    /// SHA-256 точных байтов описания по RFC 8785, без подписи и самого хеша.
    ///
    /// # Errors
    /// Описание не представимо в каноническом JSON.
    pub fn input_hash(&self) -> serde_json::Result<String> {
        let canonical = self.description()?;
        Ok(format!("{:x}", Sha256::digest(canonical)))
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(())
}

impl Bundle {
    /// Подготавливает все дорожки завершённой записи, сверяя авторов с составом встречи.
    /// При ошибке временные файлы закрываются и удаляются.
    ///
    /// # Errors
    /// Нарушена целостность, неизвестный автор, превышен лимит длительности
    /// либо не удалось прочесть или закодировать звук.
    pub fn prepare(folder: &Path, accounts: &HashSet<String>) -> io::Result<(Manifest, Self)> {
        Self::prepare_until(folder, accounts, &AtomicBool::new(false))
    }

    /// Отдельный путь для локальной записи без журнала и состава команды.
    /// # Errors
    /// Дорожки не соответствуют предварительной проверке или отменена обработка.
    pub fn prepare_local(
        recording: kiotalk_core::recording::local::Import,
        cancel: &AtomicBool,
    ) -> io::Result<(Manifest, Self)> {
        check_cancel(cancel)?;
        let (manifest, files) = recording.into_tracks()?;
        let members = manifest.participants.iter().map(|p| p.identity.clone()).collect();
        let mut tracks = files
            .into_iter()
            .zip(manifest.participants.iter().map(|t| t.sample_count).collect::<Vec<_>>());
        Self::encode_tracks(
            manifest,
            &members,
            cancel,
            |_| tracks.next().ok_or_else(|| io::ErrorKind::InvalidData.into()),
            |_| tempfile::tempfile(),
            std::convert::identity,
        )
    }

    /// Подготовка с отменой между блоками при потере назначения.
    /// # Errors
    /// Проверка WAV, кодирование или отмена.
    pub fn prepare_until(
        folder: &Path,
        accounts: &HashSet<String>,
        cancel: &AtomicBool,
    ) -> io::Result<(Manifest, Self)> {
        Self::build(
            folder,
            accounts,
            cancel,
            |_| tempfile::tempfile(),
            std::convert::identity,
        )
    }

    /// Описание для регистрации без временных файлов. В памяти одна дорожка,
    /// в возвращаемом комплекте нет дескрипторов, пригодных для распознавания.
    ///
    /// # Errors
    /// Те же проверки, что в prepare, а также отмена или нехватка памяти.
    pub fn describe(
        folder: &Path,
        accounts: &HashSet<String>,
        cancel: &AtomicBool,
    ) -> io::Result<(Manifest, Bundle<()>)> {
        Bundle::build(
            folder,
            accounts,
            cancel,
            |count| {
                let mut bytes = Vec::new();
                let capacity = usize::try_from(count.div_ceil(3) * 3 + 65536).map_err(io::Error::other)?;
                bytes.try_reserve_exact(capacity).map_err(io::Error::other)?;
                Ok(Cursor::new(bytes))
            },
            drop,
        )
    }
}

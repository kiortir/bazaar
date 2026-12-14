//! Ручной импорт не создаёт записи в общем журнале. Для v1 строим шкалу
//! только в памяти. После сбоя писателя работаем исключительно с копией.
#[cfg(test)]
mod tests;

use super::{
    SAMPLE_RATE, legacy,
    manifest::{Manifest, Participant, Status, invalid, rfc3339, valid_filename},
    seal,
    wav::wav_header,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Complete,
    Legacy,
    Incomplete,
}

pub struct Import {
    kind: Kind,
    folder: PathBuf,
    names: Vec<String>,
    manifest: Manifest,
}

fn from_legacy(old: legacy::Legacy) -> Manifest {
    let mut duration_ms = 0;
    let participants = old
        .participants
        .into_iter()
        .enumerate()
        .map(|(i, t)| {
            let offset = t.approximate_offset_samples;
            duration_ms = duration_ms.max(offset.saturating_add(t.sample_count).div_ceil(48));
            Participant {
                track_id: format!("local-{i}"),
                offset_samples: offset,
                sample_count: t.sample_count,
                file: t.file,
                name: t.name,
                identity: t.identity,
                joined_at: t.joined_at,
                left_at: Some(t.left_at.unwrap_or_else(|| old.ended_at.clone())),
            }
        })
        .collect();
    Manifest {
        format_version: 2,
        recording_id: Uuid::now_v7().to_string(),
        duration_ms,
        room: old.room,
        status: Status::Complete,
        interrupted_reason: None,
        started_at: old.started_at,
        ended_at: Some(old.ended_at),
        audio: super::manifest::AudioFormat {
            format: "wav".into(),
            sample_rate: SAMPLE_RATE,
            channels: 1,
            bits: 16,
        },
        participants,
    }
}

// У писателя длины в заголовке могут отставать от уже записанных отсчётов.
// Другие изменения формата, обрезанные отсчёты и исчезнувшие данные не исправляем.
fn unfinished(path: &Path) -> io::Result<(File, u64)> {
    let mut file = seal::regular(path)?;
    let mut header = [0; 44];
    file.read_exact(&mut header)?;
    let bytes = file.metadata()?.len().checked_sub(44).ok_or_else(invalid)?;
    if bytes == 0 || bytes % 2 != 0 || bytes > u64::from(u32::MAX - 36) {
        return Err(invalid());
    }
    let declared = u32::from_le_bytes(header[40..44].try_into().map_err(|_| invalid())?);
    if u64::from(declared) > bytes || declared % 2 != 0 || header != wav_header(SAMPLE_RATE, declared) {
        return Err(invalid());
    }
    Ok((file, bytes / 2))
}

fn salvage(folder: &Path) -> io::Result<Manifest> {
    let mut m: Manifest = serde_json::from_slice(&seal::manifest_bytes(folder)?).map_err(|_| invalid())?;
    if m.format_version != 2 || !m.audio.supported() {
        return Err(invalid());
    }
    let mut seen = std::collections::HashSet::new();
    for t in &mut m.participants {
        if !valid_filename(&t.file) || !seen.insert(t.file.to_ascii_lowercase()) {
            return Err(invalid());
        }
        let (_, count) = unfinished(&folder.join(&t.file))?;
        if count < t.sample_count {
            return Err(invalid());
        }
        t.sample_count = count;
        m.duration_ms = m
            .duration_ms
            .max(t.offset_samples.checked_add(count).ok_or_else(invalid)?.div_ceil(48));
    }
    let start = humantime::parse_rfc3339(&m.started_at).map_err(|_| invalid())?;
    let end = start
        .checked_add(Duration::from_millis(m.duration_ms))
        .ok_or_else(invalid)?;
    m.ended_at.get_or_insert_with(|| rfc3339(end));
    for t in &mut m.participants {
        if t.left_at.is_none() {
            t.left_at.clone_from(&m.ended_at);
        }
    }
    m.status = Status::Complete;
    m.interrupted_reason = None;
    m.validate()?;
    Ok(m)
}

impl Import {
    /// # Errors
    /// Неизвестный формат, утрата данных, несогласованный или подменённый файл.
    pub fn open(folder: &Path) -> io::Result<Self> {
        let (kind, manifest) = if folder.join("sealed.json").try_exists()? {
            (Kind::Complete, seal::open(folder)?)
        } else if let Ok(old) = legacy::open(folder) {
            (Kind::Legacy, from_legacy(old))
        } else {
            let mut m = salvage(folder)?;
            m.recording_id = Uuid::now_v7().to_string();
            (Kind::Incomplete, m)
        };
        Self::plan(folder, kind, manifest)
    }

    /// Сохранить идентификатор может только та копия, которую автор
    /// восстанавливает из журнала своей общей встречи.
    /// # Errors
    /// Файлы не совпадают с журналом или встреча уже завершена.
    pub fn registered(folder: &Path, recording: &str, room: &str) -> io::Result<Self> {
        let manifest = salvage(folder)?;
        if manifest.recording_id != recording || manifest.room != room || folder.join("sealed.json").try_exists()? {
            return Err(invalid());
        }
        Self::plan(folder, Kind::Incomplete, manifest)
    }

    fn plan(folder: &Path, kind: Kind, mut manifest: Manifest) -> io::Result<Self> {
        let names = manifest
            .participants
            .iter_mut()
            .enumerate()
            .map(|(i, t)| std::mem::replace(&mut t.file, format!("track-{i:04}.wav")))
            .collect();
        manifest.validate()?;
        Ok(Self {
            kind,
            folder: folder.to_owned(),
            names,
            manifest,
        })
    }
    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }
    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Проверенные дескрипторы для локального кодирования. Неполную запись
    /// сначала нужно восстановить в новом каталоге и проверить заново.
    /// # Errors
    /// Запись не завершена или дорожка изменилась после выбора.
    pub fn into_tracks(self) -> io::Result<(Manifest, Vec<File>)> {
        if self.kind == Kind::Incomplete {
            return Err(invalid());
        }
        let files = self
            .names
            .iter()
            .zip(&self.manifest.participants)
            .map(|(name, t)| {
                let (file, count) = seal::open_pcm(&self.folder.join(name))?;
                if count != t.sample_count {
                    return Err(invalid());
                }
                Ok(file)
            })
            .collect::<io::Result<_>>()?;
        Ok((self.manifest, files))
    }

    /// Записывает проверенные отсчёты только в пустую папку копии.
    /// # Errors
    /// Изменилась запись, отмена, недоступный диск или нехватка места.
    pub fn restore(&self, dest: &Path, cancel: &AtomicBool) -> io::Result<()> {
        if self.kind != Kind::Incomplete
            || dest.read_dir()?.next().is_some()
            || dest.canonicalize()?.starts_with(self.folder.canonicalize()?)
        {
            return Err(invalid());
        }
        let mut buf = vec![0; 1024 * 1024];
        for (name, t) in self.names.iter().zip(&self.manifest.participants) {
            let (mut input, count) = unfinished(&self.folder.join(name))?;
            if count != t.sample_count {
                return Err(invalid());
            }
            let mut output = File::create_new(dest.join(&t.file))?;
            let mut left = usize::try_from(count * 2).map_err(|_| invalid())?;
            output.write_all(&wav_header(SAMPLE_RATE, u32::try_from(left).map_err(|_| invalid())?))?;
            while left > 0 {
                if cancel.load(Ordering::Acquire) {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let n = left.min(buf.len());
                input.read_exact(&mut buf[..n])?;
                output.write_all(&buf[..n])?;
                left -= n;
            }
            if input.read(&mut buf[..1])? != 0 {
                return Err(invalid());
            }
            output.sync_all()?;
        }
        seal::finish(dest, &self.manifest).map_err(io::Error::other)?;
        seal::open(dest).map(|_| ())
    }
}

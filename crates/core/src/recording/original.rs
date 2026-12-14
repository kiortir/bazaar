//! Оригинал отличается от входа распознавателя. Отпечаток включает все
//! байты WAV и положение каждой дорожки на общей шкале. Пути и имена в
//! него не входят, получатель может выбрать другую папку и имена файлов.
#[cfg(test)]
mod tests;

use super::{
    SAMPLE_RATE,
    manifest::{Manifest, invalid},
    seal,
    wav::WAV_HEADER_BYTES,
};
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub sha256: String,
    pub bytes: u64,
}
pub const BLOCK_BYTES: usize = 1024 * 1024;

fn field(hash: &mut Sha256, value: &str) {
    hash.update((value.len() as u64).to_le_bytes());
    hash.update(value.as_bytes());
}

/// Считает отдельный SHA-256 только по завершённой записи. В памяти
/// находится один блок независимо от длины разговора.
///
/// # Errors
/// Отмена, повреждение записи, несогласованный состав или ошибка диска.
pub fn fingerprint(folder: &Path, recording_id: &str, cancel: &AtomicBool) -> io::Result<Fingerprint> {
    inspect(folder, recording_id, cancel, |_, _| {}).map(|(_, hash)| hash)
}

/// Возвращает список дорожек в порядке подсчёта хеша. Наблюдатель
/// получает ровно те байты, которые вошли в общий отпечаток WAV.
/// # Errors
/// Файлы неполны, операция отменена или не удалось прочесть дорожку.
pub fn inspect(
    folder: &Path,
    recording_id: &str,
    cancel: &AtomicBool,
    mut block: impl FnMut(usize, &[u8]),
) -> io::Result<(Manifest, Fingerprint)> {
    let mut manifest = seal::open(folder)?;
    if manifest.recording_id != recording_id {
        return Err(invalid());
    }
    manifest
        .participants
        .sort_unstable_by(|a, b| a.track_id.cmp(&b.track_id));
    let mut hash = Sha256::new();
    hash.update(b"kiotalk/wav-original/v1\0");
    field(&mut hash, &manifest.recording_id);
    hash.update(manifest.duration_ms.to_le_bytes());
    hash.update((manifest.participants.len() as u64).to_le_bytes());
    let mut bytes = 0u64;
    let mut buf = vec![0u8; BLOCK_BYTES];
    for (index, track) in manifest.participants.iter().enumerate() {
        let (mut file, count) = seal::open_pcm(&folder.join(&track.file))?;
        if count != track.sample_count {
            return Err(invalid());
        }
        let size = WAV_HEADER_BYTES + count * 2;
        bytes = bytes.checked_add(size).ok_or_else(invalid)?;
        field(&mut hash, &track.track_id);
        field(&mut hash, &track.identity);
        hash.update(track.offset_samples.to_le_bytes());
        hash.update(size.to_le_bytes());
        file.rewind()?;
        let mut remaining = size;
        while remaining > 0 {
            if cancel.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = usize::try_from(remaining.min(buf.len() as u64)).map_err(|_| invalid())?;
            file.read_exact(&mut buf[..n])?;
            hash.update(&buf[..n]);
            block(index, &buf[..n]);
            remaining -= n as u64;
        }
        if file.read(&mut buf[..1])? != 0 {
            return Err(invalid());
        }
    }
    Ok((
        manifest,
        Fingerprint {
            sha256: format!("{:x}", hash.finalize()),
            bytes,
        },
    ))
}

/// Время реплики задано от старта встречи, а не от подключения говорящего.
/// Возвращает только PCM нужной дорожки. Длинная реплика читается частями.
///
/// # Errors
/// Нет такой дорожки, неверные границы или изменившийся файл.
pub fn excerpt(
    folder: &Path,
    manifest: &Manifest,
    track_id: &str,
    account: &str,
    start_ms: u64,
    end_ms: u64,
) -> io::Result<Vec<u8>> {
    manifest.validate()?;
    if end_ms <= start_ms || end_ms > manifest.duration_ms || end_ms - start_ms > 120_000 {
        return Err(invalid());
    }
    let track = manifest
        .participants
        .iter()
        .find(|p| p.track_id == track_id && p.identity == account)
        .ok_or_else(invalid)?;
    let local = |ms: u64| {
        ms.saturating_mul(u64::from(SAMPLE_RATE / 1000))
            .saturating_sub(track.offset_samples)
            .min(track.sample_count)
    };
    let first = local(start_ms);
    let last = local(end_ms);
    if last <= first {
        return Err(invalid());
    }
    let (mut file, count) = seal::open_pcm(&folder.join(&track.file))?;
    if count != track.sample_count {
        return Err(invalid());
    }
    file.seek(SeekFrom::Start(WAV_HEADER_BYTES + first * 2))?;
    let mut pcm = vec![0; usize::try_from((last - first) * 2).map_err(|_| invalid())?];
    file.read_exact(&mut pcm)?;
    Ok(pcm)
}

//! Последняя операция писателя — атомарное появление sealed.json.
//! Даже целый manifest.json со статусом complete без неё недостаточен.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    MANIFEST_FILE, RecordingError, SAMPLE_RATE,
    manifest::{Manifest, invalid, manifest_text},
    wav::{WAV_HEADER_BYTES, wav_header},
};

const SEAL: &str = "sealed.json";
/// Ограничиваем память при открытии повреждённой папки.
const MANIFEST_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Seal {
    format_version: u32,
    recording_id: String,
    manifest_sha256: String,
}

impl Seal {
    fn new(manifest: &Manifest, bytes: &[u8]) -> Self {
        Self {
            format_version: manifest.format_version,
            recording_id: manifest.recording_id.clone(),
            manifest_sha256: format!("{:x}", Sha256::digest(bytes)),
        }
    }
}

pub(super) fn regular(path: &Path) -> io::Result<File> {
    let info = path.symlink_metadata()?;
    if !info.is_file() {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if info.file_attributes() & REPARSE_POINT != 0 {
            return Err(invalid());
        }
    }
    File::open(path)
}

fn limited(path: &Path, maximum: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    regular(path)?.take(maximum + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > maximum {
        return Err(invalid());
    }
    Ok(bytes)
}

pub(super) fn manifest_bytes(folder: &Path) -> io::Result<Vec<u8>> {
    limited(&folder.join(MANIFEST_FILE), MANIFEST_LIMIT)
}

/// Читаем только собственный PCM WAV с фиксированным заголовком.
pub(super) fn samples(path: &Path) -> io::Result<u64> {
    open_pcm(path).map(|(_, count)| count)
}

/// Открывает проверенный WAV на первом отсчёте. Читатель сравнивает
/// число отсчётов с манифестом и читает из этого же дескриптора.
///
/// # Errors
/// Ошибка открытия, неподдерживаемый формат, пустой или оборванный WAV.
pub fn open_pcm(path: &Path) -> io::Result<(File, u64)> {
    let mut file = regular(path)?;
    let mut header = [0; 44];
    file.read_exact(&mut header)?;
    let size = file
        .metadata()?
        .len()
        .checked_sub(WAV_HEADER_BYTES)
        .ok_or_else(invalid)?;
    let data = u32::try_from(size).map_err(|_| invalid())?;
    if data > u32::MAX - 36 || data % 2 != 0 || data == 0 || header != wav_header(SAMPLE_RATE, data) {
        return Err(invalid());
    }
    Ok((file, size / 2))
}

fn check_tracks(folder: &Path, manifest: &Manifest) -> io::Result<()> {
    manifest.validate()?;
    for track in &manifest.participants {
        if samples(&folder.join(&track.file))? != track.sample_count {
            return Err(invalid());
        }
    }
    Ok(())
}

/// В отличие от промежуточного обновления, при неудаче rename писать
/// на месте нельзя. Неполная метка не должна стать видимой.
fn commit(folder: &Path, name: &str, bytes: &[u8]) -> Result<(), RecordingError> {
    let path = folder.join(name);
    let temporary = folder.join(format!(".{name}.tmp"));
    let fail = |e| RecordingError::File(path.clone(), e);
    let mut file = File::create_new(&temporary).map_err(fail)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    written.and_then(|()| fs::rename(&temporary, &path)).map_err(fail)?;
    #[cfg(unix)]
    File::open(folder).and_then(|dir| dir.sync_all()).map_err(fail)?;
    Ok(())
}

/// Завершает новую запись или проверенную локальную копию.
/// # Errors
/// Файлы повреждены, нет места либо каталог уже содержит манифест.
pub fn finish(folder: &Path, manifest: &Manifest) -> Result<(), RecordingError> {
    let fail = |e| RecordingError::File(folder.join(MANIFEST_FILE), e);
    check_tracks(folder, manifest).map_err(fail)?;
    let bytes = manifest_text(manifest).map_err(fail)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(fail(invalid()));
    }
    commit(folder, MANIFEST_FILE, &bytes)?;
    let seal = serde_json::to_vec(&Seal::new(manifest, &bytes)).map_err(|_| fail(invalid()))?;
    commit(folder, SEAL, &seal)
}

/// Повторная проверка перед работой с известной папкой текущего профиля.
///
/// # Errors
/// Нет метки, изменился манифест, файл отсутствует или расходится с заголовком.
pub fn open(folder: &Path) -> io::Result<Manifest> {
    let seal: Seal = serde_json::from_slice(&limited(&folder.join(SEAL), 4096)?).map_err(|_| invalid())?;
    let bytes = manifest_bytes(folder)?;
    let manifest: Manifest = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if seal != Seal::new(&manifest, &bytes) {
        return Err(invalid());
    }
    check_tracks(folder, &manifest)?;
    Ok(manifest)
}

//! Единственный временный файл с локально выбранным именем. Даже после
//! аварии в нём только шифротекст. Ключ и таблица смещений живут в памяти.
use super::{Error, Result, frame::Position};
use chacha20poly1305::{
    AeadCore, KeyInit, XChaCha20Poly1305, XNonce,
    aead::{AeadInPlace, OsRng},
};
use kiotalk_asr::bundle::Bundle;
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_NOT_CONTENT_INDEXED, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TEMPORARY,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetDiskFreeSpaceExW,
};
use zeroize::Zeroizing;

const PREFIX: &str = "kt-block-";
const SUFFIX: &str = ".partial";
const RANDOM: usize = 24;
const TAG: u64 = 16;

pub(super) fn folder(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

fn available(path: &Path) -> io::Result<u64> {
    let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: строка завершается нулём, указатель свободного места доступен до возврата.
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &raw mut free, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

pub(crate) fn cleanup(root: &Path) -> io::Result<()> {
    let dir = root.join("transfers");
    let _guard = match folder(&dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix(PREFIX))
            .and_then(|s| s.strip_suffix(SUFFIX))
        else {
            continue;
        };
        if id.len() != RANDOM || !id.bytes().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        let info = entry.path().symlink_metadata()?;
        if info.is_file() && info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
            // У действующей передачи файл открыт без совместного доступа.
            match fs::remove_file(entry.path()) {
                Err(e) if e.kind() == io::ErrorKind::NotFound || matches!(e.raw_os_error(), Some(5 | 32)) => (),
                other => other?,
            }
        }
    }
    Ok(())
}

struct Record {
    at: u64,
    nonce: XNonce,
    len: usize,
}

pub(super) struct Disk {
    file: tempfile::NamedTempFile,
    _guard: File,
    cipher: XChaCha20Poly1305,
    records: HashMap<Position, Record>,
    pub bytes: u64,
}

impl Disk {
    #[cfg(test)]
    pub(super) fn file_for_test(&mut self) -> &mut File {
        self.file.as_file_mut()
    }

    pub fn create(root: &Path, map: &Bundle<()>, quota: u64) -> Result<Self> {
        let need = map
            .tracks
            .iter()
            .try_fold(0_u64, |sum, t| {
                sum.checked_add(t.bytes)?
                    .checked_add(TAG.checked_mul(t.block_hashes.len() as u64)?)
            })
            .ok_or(Error::Inventory)?;
        Self::sized(root, need, quota)
    }

    pub(super) fn sized(root: &Path, need: u64, quota: u64) -> Result<Self> {
        let path = root.join("transfers");
        fs::create_dir_all(&path)?;
        let guard = folder(&path)?;
        if need > quota || need > available(&path)? {
            return Err(Error::Space);
        }
        let file = tempfile::Builder::new()
            .prefix(PREFIX)
            .suffix(SUFFIX)
            .rand_bytes(RANDOM)
            .make_in(&path, |p| {
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .share_mode(0)
                    .attributes(FILE_ATTRIBUTE_TEMPORARY | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED)
                    .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
                    .open(p)
            })?;
        let key = Zeroizing::new(XChaCha20Poly1305::generate_key(&mut OsRng));
        Ok(Self {
            file,
            _guard: guard,
            cipher: XChaCha20Poly1305::new(&key),
            records: HashMap::new(),
            bytes: 0,
        })
    }

    pub fn has(&self, pos: Position) -> bool {
        self.records.contains_key(&pos)
    }

    pub fn write(&mut self, pos: Position, mut bytes: Zeroizing<Vec<u8>>) -> Result<()> {
        if self.has(pos) {
            return Ok(());
        }
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let len = bytes.len();
        self.cipher
            .encrypt_in_place(&nonce, &pos.aad(), &mut *bytes)
            .map_err(|_| Error::Storage)?;
        let file = self.file.as_file_mut();
        let at = file.seek(SeekFrom::End(0))?;
        file.write_all(&bytes)?;
        file.sync_data()?;
        self.records.insert(pos, Record { at, nonce, len });
        self.bytes += len as u64;
        Ok(())
    }

    pub fn read(&mut self, pos: Position) -> Result<Zeroizing<Vec<u8>>> {
        let entry = self.records.get(&pos).ok_or(Error::Corrupt)?;
        let mut data = Zeroizing::new(vec![0; entry.len + 16]);
        let file = self.file.as_file_mut();
        file.seek(SeekFrom::Start(entry.at))?;
        file.read_exact(&mut data)?;
        self.cipher
            .decrypt_in_place(&entry.nonce, &pos.aad(), &mut *data)
            .map_err(|_| Error::Corrupt)?;
        Ok(data)
    }
}

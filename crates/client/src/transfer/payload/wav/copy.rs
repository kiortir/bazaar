//! Только полностью проверенный каталог получает постоянное имя.
//! Не принимаем пути от отправителя и не заменяем существующие оригиналы.
use super::super::disk;
use super::{Disk, Error, Inventory, Permission, Result, filename, original, seal};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use tempfile::TempDir;

const PREFIX: &str = "kt-wav-";
const SUFFIX: &str = ".partial";
const LOCK: &str = ".writing";

pub(crate) fn location(root: &Path, base: &str, account: &str, meeting: &str) -> PathBuf {
    let key = Sha256::new()
        .chain_update(base.trim_end_matches('/'))
        .chain_update([0])
        .chain_update(account)
        .chain_update([0])
        .chain_update(meeting)
        .finalize();
    root.join("originals").join(format!("{key:x}"))
}

pub(crate) fn cleanup(root: &Path) -> io::Result<()> {
    let path = root.join("originals");
    let _guard = match disk::folder(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for entry in fs::read_dir(&path)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|n| n.strip_prefix(PREFIX))
            .and_then(|n| n.strip_suffix(SUFFIX))
        else {
            continue;
        };
        if id.len() != 24 || !id.bytes().all(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        let dir = entry.path();
        let Ok(guard) = disk::folder(&dir) else { continue };
        let lock = dir.join(LOCK);
        let Ok(marker) = File::options().read(true).write(true).share_mode(0).open(&lock) else {
            continue;
        };
        clear(&dir, guard, marker)?;
    }
    Ok(())
}

fn clear(dir: &Path, guard: File, marker: File) -> io::Result<()> {
    // Не следуем по ссылкам и не удаляем посторонние файлы.
    for item in fs::read_dir(dir)? {
        let item = item?;
        let name = item.file_name();
        let Some(name) = name.to_str() else { continue };
        if item.file_type()?.is_file()
            && (matches!(
                name,
                "manifest.json" | "sealed.json" | ".manifest.json.tmp" | ".sealed.json.tmp"
            ) || name
                .strip_prefix("track-")
                .and_then(|s| s.strip_suffix(".wav"))
                .is_some_and(|n| matches!(n.len(), 4 | 5) && n.bytes().all(|c| c.is_ascii_digit())))
        {
            fs::remove_file(item.path())?;
        }
    }
    drop(marker);
    fs::remove_file(dir.join(LOCK))?;
    drop(guard);
    let _ = fs::remove_dir(dir);

    Ok(())
}

pub(crate) struct Staged {
    lock: File,
    dir: TempDir,
    destination: PathBuf,
    _parent: File,
}
impl Staged {
    /// Сначала оставляем устойчивую к перезапуску копию с данными квитанции.
    /// Только после этого служба вправе погасить одноразовое разрешение.
    pub(crate) fn checkpoint(mut self, grant: &str, download: &str) -> Result<Pending> {
        if !valid(grant) || !valid(download) {
            return Err(Error::Inventory);
        }
        self.lock.write_all(grant.as_bytes())?;
        self.lock.write_all(download.as_bytes())?;
        self.lock.sync_all()?;
        drop(self.lock);
        let path = self.destination.with_extension("pending");
        if self.destination.try_exists()? || path.try_exists()? {
            return Err(Error::Storage);
        }
        fs::rename(self.dir.path(), &path)?;
        let _ = self.dir.keep();
        Pending::open(&self.destination)
    }
}

fn valid(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) struct Pending {
    pub(crate) grant: String,
    pub(crate) download: String,
    pub(crate) folder: PathBuf,
    marker: File,
    guard: File,
    _parent: File,
}

impl Pending {
    pub(crate) fn open(destination: &Path) -> Result<Self> {
        let folder = destination.with_extension("pending");
        let parent = disk::folder(folder.parent().ok_or(Error::Storage)?)?;
        let guard = disk::folder(&folder)?;
        let mut marker = File::options()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(folder.join(LOCK))?;
        let mut bytes = [0; 128];
        marker.read_exact(&mut bytes)?;
        let (grant, download) = bytes.split_at(64);
        let grant = std::str::from_utf8(grant).map_err(|_| Error::Corrupt)?;
        let download = std::str::from_utf8(download).map_err(|_| Error::Corrupt)?;
        if !valid(grant) || !valid(download) || marker.metadata()?.len() != 128 {
            return Err(Error::Corrupt);
        }
        Ok(Self {
            grant: grant.to_owned(),
            download: download.to_owned(),
            folder,
            marker,
            guard,
            _parent: parent,
        })
    }

    pub(crate) fn discard(self) -> Result<()> {
        clear(&self.folder, self.guard, self.marker)?;
        Ok(())
    }

    pub(crate) fn publish(self) -> Result<()> {
        let dest = self.folder.with_extension("");
        if dest.try_exists()? {
            return Err(Error::Storage);
        }
        drop(self.marker);
        drop(self.guard);
        fs::rename(&self.folder, &dest)?;
        let _ = fs::remove_file(dest.join(LOCK));
        Ok(())
    }
}

pub(super) fn assemble(
    destination: &Path,
    permission: &Permission,
    map: &Inventory,
    mut disk: Disk,
    cancel: &AtomicBool,
) -> Result<Staged> {
    let parent = destination.parent().ok_or(Error::Storage)?;
    fs::create_dir_all(parent)?;
    let guard = disk::folder(parent)?;
    if destination.try_exists()? {
        return Err(Error::Storage);
    }
    let dir = tempfile::Builder::new()
        .prefix(PREFIX)
        .suffix(SUFFIX)
        .rand_bytes(24)
        .tempdir_in(parent)?;
    let lock = File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(dir.path().join(LOCK))?;
    let mut file: Option<File> = None;
    for (pos, size, expected) in map.positions() {
        permission.check()?;
        if cancel.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if pos.block == 0 {
            if let Some(f) = file.take() {
                f.sync_all()?;
            }
            file = Some(File::create_new(dir.path().join(filename(usize::from(pos.track))))?);
        }
        let block = disk.read(pos)?;
        if block.len() != size || super::hash(&block) != expected {
            return Err(Error::Corrupt);
        }
        file.as_mut().ok_or(Error::Storage)?.write_all(&block)?;
    }
    if let Some(f) = file {
        f.sync_all()?;
    }
    drop(disk);
    seal::finish(dir.path(), &map.manifest).map_err(|_| Error::Corrupt)?;
    let b = permission.binding();
    let fp = original::fingerprint(dir.path(), &b.recording_id, cancel)?;
    if fp.sha256 != b.input_hash || fp.bytes != b.bytes {
        return Err(Error::Corrupt);
    }
    permission.check()?;
    Ok(Staged {
        lock,
        dir,
        destination: destination.into(),
        _parent: guard,
    })
}

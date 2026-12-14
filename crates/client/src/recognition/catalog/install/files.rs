//! Все пути выводятся из проверенных имён и хешей. Файлы активной версии
//! никогда не открываются на запись. Смена состояния происходит одной заменой.
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf},
};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetFileInformationByHandle,
};

use super::{Failure, Result, State};

pub(super) fn regular(path: &Path) -> Result<Option<u64>> {
    match path.symlink_metadata() {
        Ok(info) if info.is_file() && info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {
            Ok(Some(info.len()))
        }
        Ok(_) => Err(Failure::UnsafePath),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn folder(path: &Path) -> Result<File> {
    let handle = OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = handle.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Failure::UnsafePath);
    }
    Ok(handle)
}

pub(super) fn links(file: &File) -> Result<u32> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: Дескриптор живёт до конца вызова. При успехе Win32 заполняет структуру.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(info.nNumberOfLinks)
}

pub(super) fn read_file(path: &Path, exclusive: bool) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .share_mode(if exclusive { 0 } else { FILE_SHARE_READ })
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Failure::UnsafePath);
    }
    Ok(file)
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path, limit: u64) -> Result<Option<T>> {
    let Some(len) = regular(path)? else { return Ok(None) };
    if len > limit {
        return Err(Failure::Corrupt);
    }
    let file = read_file(path, false)?;
    let value = serde_json::from_reader(file.take(limit + 1)).map_err(|_| Failure::Corrupt)?;
    Ok(Some(value))
}

pub(super) fn write_json(path: &Path, body: &impl Serialize) -> Result<()> {
    regular(path)?;
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().ok_or(Failure::UnsafePath)?)?;
    tmp.write_all(&serde_json::to_vec(body).map_err(|_| Failure::Corrupt)?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn remove_file(path: &Path) -> Result<()> {
    if regular(path)?.is_some() {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub(super) fn available(path: &Path) -> Result<u64> {
    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut remaining = 0;
    // SAFETY: Путь завершается нулём, указатели на ненужные счётчики допускают null.
    if unsafe {
        GetDiskFreeSpaceExW(
            name.as_ptr(),
            &raw mut remaining,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(remaining)
}

pub(super) struct Store {
    pub root: PathBuf,
    pub sets: PathBuf,
    pub weights: PathBuf,
    pub engines: PathBuf,
    pub partial: PathBuf,
    _guard: File,
    _directories: Vec<File>,
}

impl Store {
    pub fn open(root: &Path) -> Result<Self> {
        if !root.is_absolute() || root.components().any(|v| matches!(v, std::path::Component::ParentDir)) {
            return Err(Failure::UnsafePath);
        }
        let mut directories = Vec::new();
        for dir in root
            .ancestors()
            .take_while(|p| p.parent().is_some())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            if !dir.try_exists()? {
                fs::create_dir(dir)?;
            }
            directories.push(folder(dir)?);
        }
        let lock = root.join("install.lock");
        if regular(&lock)?.is_none() {
            File::create_new(&lock)?;
        }
        let guard = read_file(&lock, true).map_err(|_| Failure::Busy)?;
        let mut child = |name: &str| -> Result<PathBuf> {
            let dir = root.join(name);
            if !dir.try_exists()? {
                fs::create_dir(&dir)?;
            }
            directories.push(folder(&dir)?);
            Ok(dir)
        };
        Ok(Self {
            root: root.to_owned(),
            sets: child("sets")?,
            weights: child("weights")?,
            engines: child("engines")?,
            partial: child("partial")?,
            _guard: guard,
            _directories: directories,
        })
    }

    pub fn load(&self) -> Result<State> {
        Ok(read_json(&self.root.join("state.json"), 8 * 1024 * 1024)?.unwrap_or_default())
    }

    pub fn save(&self, state: &State) -> Result<()> {
        write_json(&self.root.join("state.json"), state)
    }

    // Оставляем работающие версии даже после удаления из настроек. На следующем
    // открытии установщика они освободятся, если задача к этому моменту закончилась.
    pub fn recover(&self, state: &State) -> Result<bool> {
        let mut removed = false;
        for item in fs::read_dir(&self.sets)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str().filter(|s| valid_slot(s)) else {
                continue;
            };
            if [state.active.as_ref(), state.previous.as_ref()]
                .into_iter()
                .flatten()
                .any(|s| s.slot == name)
            {
                continue;
            }
            removed |= discard(&item.path()).is_ok();
        }
        Ok(removed)
    }

    pub fn ensure_idle(&self) -> Result<()> {
        for item in fs::read_dir(&self.sets)? {
            let item = item?;
            if item.file_name().to_str().is_some_and(valid_slot) {
                let _guard = folder(&item.path())?;
                let pin = item.path().join("pin");
                if regular(&pin)?.is_some() {
                    read_file(&pin, true).map_err(|_| Failure::InUse)?;
                }
            }
        }
        Ok(())
    }

    pub fn clear_partial(&self) -> Result<()> {
        for item in fs::read_dir(&self.partial)? {
            let path = item?.path();
            if path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                && matches!(path.extension().and_then(|s| s.to_str()), Some("part" | "json"))
            {
                remove_file(&path)?;
            }
        }
        Ok(())
    }

    pub fn collect(&self, state: &State) -> Result<()> {
        for dir in [&self.engines, &self.weights] {
            if dir == &self.weights && !state.purge_weights {
                continue;
            }
            for item in fs::read_dir(dir)? {
                let item = item?;
                if !item
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    continue;
                }
                let path = item.path();
                if let Ok(file) = read_file(&path, true)
                    && links(&file)? == 1
                {
                    drop(file);
                    let _ = fs::remove_file(path);
                }
            }
        }
        Ok(())
    }
}

pub(super) fn valid_slot(name: &str) -> bool {
    name.strip_prefix("set-")
        .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn discard(path: &Path) -> Result<()> {
    let guard = folder(path)?;
    let lease = path.join("pin");
    let pin = if regular(&lease)?.is_some() {
        Some(read_file(&lease, true)?)
    } else {
        None
    };
    for name in ["cpu", "cuda", "vulkan", "models"] {
        let dir = path.join(name);
        if !dir.try_exists()? {
            continue;
        }
        let sub = folder(&dir)?;
        for entry in fs::read_dir(&dir)? {
            remove_file(&entry?.path())?;
        }
        drop(sub);
        fs::remove_dir(dir)?;
    }
    drop(pin);
    remove_file(&lease)?;
    drop(guard);
    fs::remove_dir(path)?;
    Ok(())
}

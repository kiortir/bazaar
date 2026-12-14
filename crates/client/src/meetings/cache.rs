//! Список, тексты и отметка журнала меняются одним переименованием.
//! Временный файл содержит только шифротекст для текущего пользователя Windows.
use super::keys::{Operation, dpapi};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const LIMIT: u64 = 64 * 1024 * 1024;

pub(crate) struct Cache {
    scope: [u8; 32],
    path: PathBuf,
}

impl Cache {
    pub(super) fn agent(root: &Path, id: &str) -> Self {
        let digest = Sha256::new()
            .chain_update(b"kiotalk/local-agent/v1\0")
            .chain_update(id)
            .finalize();
        let path = root.join("agents").join(format!("{digest:x}.dpapi"));
        Self {
            scope: digest.into(),
            path,
        }
    }

    pub(crate) fn new(root: &Path, service: &str, account: &str, device: &str) -> Self {
        let digest = Sha256::new()
            .chain_update(b"kiotalk/history/v1\0")
            .chain_update(service)
            .chain_update([0])
            .chain_update(account)
            .chain_update([0])
            .chain_update(device)
            .finalize();
        let path = root.join("history").join(format!("{digest:x}.dpapi"));
        Self {
            scope: digest.into(),
            path,
        }
    }
    pub(crate) fn load<T: DeserializeOwned>(&self) -> io::Result<T> {
        let mut data = Vec::new();
        File::open(&self.path)?.take(LIMIT + 1).read_to_end(&mut data)?;
        if data.is_empty() || data.len() as u64 > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let json = dpapi(Operation::Open, &mut data, &mut self.scope.clone())?;
        serde_json::from_slice(&json).map_err(io::Error::other)
    }
    pub(crate) fn stage(&self, value: &impl Serialize) -> io::Result<tempfile::NamedTempFile> {
        let mut json = Zeroizing::new(serde_json::to_vec(value)?);
        if json.len() as u64 > LIMIT {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let bytes = dpapi(Operation::Protect, &mut json, &mut self.scope.clone())?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let dir = self.path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        Ok(file)
    }
    pub(crate) fn commit(&self, file: tempfile::NamedTempFile) -> io::Result<()> {
        file.persist(&self.path).map(|_| ()).map_err(|e| e.error)
    }
    pub(crate) fn clear(&self) -> io::Result<()> {
        match fs::remove_file(&self.path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_replacement_keeps_both_previous_text_and_cursor_in_the_same_profile() {
        let dir = tempfile::tempdir().unwrap();
        let cache = |service, user, device| Cache::new(dir.path(), service, user, device);
        let a = cache("local", "anna", "one");
        a.commit(a.stage(&(17, "private speech")).unwrap()).unwrap();
        let encrypted = fs::read(&a.path).unwrap();
        assert!(!encrypted.windows(14).any(|part| part == b"private speech"));
        drop(a.stage(&(18, "")).unwrap());
        assert_eq!(a.load::<(u32, String)>().unwrap(), (17, "private speech".into()));
        for foreign in [
            cache("alt", "anna", "one"),
            cache("local", "boris", "one"),
            cache("local", "anna", "two"),
        ] {
            assert!(!foreign.path.exists());
            fs::write(&foreign.path, &encrypted).unwrap();
            assert!(foreign.load::<(u32, String)>().is_err());
        }
        a.commit(a.stage(&(18, "")).unwrap()).unwrap();
        assert_eq!(a.load::<(u32, String)>().unwrap(), (18, String::new()));
        a.clear().unwrap();
        assert!(!a.path.exists());
    }
}

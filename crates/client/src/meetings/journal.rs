//! Журнал регистрации. Одна запись на исходный `recording_id`, который также
//! служит ключом повтора для отдельных команд начала и конца. Факт закрытия
//! восстанавливается из `sealed.json`, второго окна сбоя при записи итога нет.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use kiotalk_core::recording::{Recording, seal};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(windows)]
pub(crate) mod inputs;

#[derive(Clone, Debug)]
pub struct Journal {
    policy: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    directory: PathBuf,
    profile: String,
    shared: bool,
}

/// В журнал не попадают токен, имена участников, реплики и аудио.
/// Путь использует только локальный читатель, в запрос он не сериализуется.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restored_for: Option<String>,
    #[serde(default)]
    policy_hash: Option<String>,
    profile: String,
    #[serde(default)]
    shared: bool,
    recording_id: String,
    server_id: String,
    room_id: String,
    room_sid: Option<String>,
    started_at_ms: u64,
    folder: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Pending {
    pub(crate) restored_for: Option<String>,
    pub policy_hash: Option<String>,
    pub shared: bool,
    pub recording_id: String,
    pub server_id: String,
    pub room_id: String,
    pub room_sid: Option<String>,
    pub started_at_ms: u64,
    pub folder: PathBuf,
    /// При отсутствии подтверждения допускается только локальное восстановление.
    pub verified_duration_ms: Option<u64>,
    pub observed_account_ids: Vec<String>,
}

impl Journal {
    /// Сохраняем именно тот список, который был виден при нажатии кнопки записи.
    pub fn set_policy(&self, hash: Option<String>) {
        if let Ok(mut policy) = self.policy.lock() {
            *policy = hash;
        }
    }

    /// Независимый каталог для каждой пары служба / аккаунт.
    #[must_use]
    pub fn new(root: &Path, service_url: &str, account_id: &str) -> Self {
        let profile = format!(
            "{:x}",
            Sha256::new()
                .chain_update(service_url.trim_end_matches('/').as_bytes())
                .chain_update([0])
                .chain_update(account_id.as_bytes())
                .finalize()
        );
        Self {
            directory: root.join(&profile),
            policy: std::sync::Arc::default(),
            profile,
            shared: false,
        }
    }

    /// Разрешение фиксируется до записи. Обновление старой службы не отправит
    /// историю, в которой участники не видели уведомления об общей обработке.
    #[must_use]
    pub fn with_registration(mut self, enabled: bool) -> Self {
        self.shared = enabled;
        self
    }

    pub(crate) fn entry(
        &self,
        recording: &Recording,
        server_id: &str,
        room_id: &str,
        instance: Option<String>,
        started_at_ms: u64,
    ) -> Entry {
        Entry {
            restored_for: None,
            policy_hash: self.policy.lock().ok().and_then(|p| p.clone()),
            profile: self.profile.clone(),
            shared: self.shared,
            recording_id: recording.manifest().recording_id.clone(),
            server_id: server_id.to_owned(),
            room_id: room_id.to_owned(),
            room_sid: instance,
            started_at_ms,
            folder: recording.folder().to_path_buf(),
        }
    }

    pub(crate) fn remember(&self, entry: &Entry) -> io::Result<()> {
        fs::create_dir_all(&self.directory)?;
        let path = self.directory.join(format!("{}.json", entry.recording_id));
        let bytes = serde_json::to_vec(entry).map_err(io::Error::other)?;
        let temporary = path.with_extension("tmp");
        let mut file = File::create_new(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(temporary, path)?;
        #[cfg(unix)]
        File::open(&self.directory)?.sync_all()?;
        Ok(())
    }

    /// Перечитывает только каталог заданного профиля, без поиска по дискам.
    /// Проверка выполняется заново при каждом чтении, в том числе после аварии.
    /// Отсутствие SID или сомнение в составе должно блокировать общую выдачу.
    ///
    /// # Errors
    /// Недоступен локальный журнал. Отдельная испорченная строка не блокирует остальные.
    pub fn recover(&self) -> io::Result<Vec<Pending>> {
        self.read_entries(false)
    }

    pub(crate) fn read_entries(&self, only_unsent: bool) -> io::Result<Vec<Pending>> {
        let entries = match fs::read_dir(&self.directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        let mut pending = Vec::new();
        for file in entries {
            let file = file?;
            let path = file.path();
            if !file.file_type()?.is_file() || path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            match self.read(&path) {
                Ok(entry) if only_unsent && !entry.shared => (),
                #[cfg(windows)]
                Ok(entry) if only_unsent && inputs::delivered(&path, &entry) => (),
                Ok(entry) => pending.push(Self::verify(entry)),
                Err(e) => log::warn!("недоступна запись журнала встреч ({:?})", e.kind()),
            }
        }
        pending.sort_by(|a, b| a.recording_id.cmp(&b.recording_id));
        Ok(pending)
    }

    fn read(&self, path: &Path) -> io::Result<Entry> {
        // Запас для максимальной длины пути Windows в UTF-8.
        const LIMIT: u64 = 256 * 1024;
        let mut bytes = Vec::new();
        File::open(path)?.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let entry: Entry = serde_json::from_slice(&bytes).map_err(|_| io::ErrorKind::InvalidData)?;
        if entry.profile != self.profile
            || !entry.folder.is_absolute()
            || path.file_stem().and_then(|name| name.to_str()) != Some(entry.recording_id.as_str())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(entry)
    }

    fn verify(entry: Entry) -> Pending {
        let verified = seal::open(&entry.folder)
            .ok()
            .filter(|recording| recording.recording_id == entry.recording_id);
        let verified_duration_ms = verified.as_ref().map(|m| m.duration_ms);
        let mut observed_account_ids: Vec<_> = verified
            .into_iter()
            .flat_map(|m| m.participants.into_iter().map(|p| p.identity))
            .collect();
        observed_account_ids.sort();
        observed_account_ids.dedup();
        Pending {
            restored_for: entry.restored_for,
            policy_hash: entry.policy_hash,
            shared: entry.shared,
            observed_account_ids,
            recording_id: entry.recording_id,
            server_id: entry.server_id,
            room_id: entry.room_id,
            room_sid: entry.room_sid,
            started_at_ms: entry.started_at_ms,
            folder: entry.folder,
            verified_duration_ms,
        }
    }

    #[cfg(windows)]
    pub(crate) fn acknowledge(&self, entry: &Pending, receipt: &[u8]) -> io::Result<()> {
        self.mark(&entry.recording_id, "ack", receipt)
    }

    #[cfg(windows)]
    fn mark(&self, recording: &str, extension: &str, receipt: &[u8]) -> io::Result<()> {
        // Только идентификатор, ранее прочитанный из одноимённого файла этого журнала.
        let path = self.directory.join(format!("{recording}.{extension}"));
        if path.parent() != Some(self.directory.as_path()) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.directory)?;
        tmp.write_all(receipt)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| e.error)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;

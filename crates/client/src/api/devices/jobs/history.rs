//! История одного профиля. Сверка и запрос текста идут по очереди.
//! При выходе закрываем право на запись, даже если ответ уже в пути.
mod sync;
#[cfg(test)]
mod tests;

use super::{ApiError, Author, Command, Control, Error, Transcript, connect, decode, read, valid_segment};
use crate::meetings::cache::Cache;
use kiotalk_publication::history::Meeting;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone, Serialize, Deserialize)]
struct Cached {
    #[serde(skip)]
    search: Arc<OnceLock<String>>,
    digest: String,
    text: Arc<Transcript>,
    opened: i64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub rows: HashMap<String, Meeting>,
    cursor: String,
    texts: HashMap<String, Cached>,
    seen: HashMap<String, u32>,
    pub synced_ms: i64,
    checked_ms: i64,
}

impl Snapshot {
    pub(crate) fn shared_text(&self, id: &str) -> Option<Arc<Transcript>> {
        self.texts.get(id).map(|entry| Arc::clone(&entry.text))
    }

    #[must_use]
    pub fn text(&self, id: &str) -> Option<&Transcript> {
        self.texts.get(id).map(|v| v.text.as_ref())
    }

    /// Строка поиска строится один раз на проверенную версию и живёт только в памяти.
    #[must_use]
    pub(crate) fn contains(&self, id: &str, lowercase: &str) -> bool {
        self.texts.get(id).is_some_and(|t| {
            t.search
                .get_or_init(|| {
                    let mut index = String::new();
                    for s in &t.text.segments {
                        index.push_str(&s.text.to_lowercase());
                        index.push('\n');
                    }
                    index
                })
                .contains(lowercase)
        })
    }

    fn prune(&mut self) {
        self.texts.retain(|id, c| {
            self.rows.get(id).is_some_and(|m| {
                let r = &c.text.revision;
                r.server_id == m.server_id
                    && r.meeting_id == *id
                    && r.author_id == m.author.account_id
                    && m.version
                        .as_ref()
                        .is_some_and(|v| v.has_key && u64::from(v.revision) == r.revision && v.digest == c.digest)
            })
        });
        self.seen.retain(|id, _| self.rows.contains_key(id));
    }

    fn notices(&mut self, initial: bool) -> Vec<String> {
        let mut out = Vec::new();
        for (id, m) in &self.rows {
            if let Some(v) = m.version.as_ref().filter(|v| v.has_key) {
                let last = self.seen.entry(id.clone()).or_default();
                if *last < v.revision {
                    *last = v.revision;
                    if !initial {
                        out.push(id.clone());
                    }
                }
            }
        }
        out.sort_by_key(|id| std::cmp::Reverse(self.rows[id].started_at_ms));
        out
    }

    fn open(&mut self, source: &Author<'_>, id: &str) -> Result<(), Error> {
        let Some(m) = self.rows.get(id) else { return Ok(()) };
        let Some(v) = m.version.as_ref().filter(|v| v.has_key) else {
            return Ok(());
        };
        if !self.texts.contains_key(id) {
            let text = read::verified(source, id, &m.server_id, v.revision, &v.digest)?;
            if text.revision.author_id != m.author.account_id {
                return Err(Error::Conflict);
            }
            self.texts.insert(
                id.to_owned(),
                Cached {
                    search: Arc::default(),
                    digest: v.digest.clone(),
                    text: Arc::new(text),
                    opened: self.synced_ms,
                },
            );
        }
        Ok(())
    }
}

pub struct Update {
    pub snapshot: Arc<Snapshot>,
    pub notices: Vec<String>,
    pub offline: bool,
    pub text_error: bool,
}

pub struct History {
    root: PathBuf,
    base: String,
    account: String,
    device: String,
    control: Control,
    cache: Cache,
    commit: Mutex<()>,
    current: Mutex<Option<Arc<Snapshot>>>,
}

impl History {
    /// Сверка прав для каждого локального запроса. Не двигаем курсор клиента,
    /// не помечаем уведомления прочитанными и не запускаем повторную обработку.
    pub(crate) fn for_agent(
        &self,
        token: &str,
        allowed: &std::collections::BTreeSet<String>,
        open: Option<&str>,
    ) -> Result<Snapshot, Error> {
        let dir = self.root.join("meeting-keys");
        let source = connect(&self.root, &dir, &self.base, token, &self.account, &self.control)?;
        if source.device != self.device {
            return Err(Error::Local);
        }
        // Удалённое отключение интеграций должно действовать и в открытом окне.
        if !source
            .client
            .capabilities()?
            .is_some_and(|c| c.features.agents && c.features.history)
        {
            return Err(Error::Api(ApiError::Rejected));
        }
        let mut data = self
            .current
            .lock()
            .map_err(|_| Error::Local)?
            .as_deref()
            .cloned()
            .unwrap_or_default();
        sync::reconcile(&source, &mut data, true)?;
        data.rows.retain(|_, m| allowed.contains(&m.server_id));
        data.prune();
        if let Some(id) = open {
            data.open(&source, id)?;
        }
        source.client.check()?;
        Ok(data)
    }

    #[must_use]
    pub fn new(root: &Path, base: &str, account: &str, device: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            root: root.into(),
            base: base.into(),
            account: account.into(),
            device: device.into(),
            control: Control::default(),
            cache: Cache::new(root, base, account, device),
            commit: Mutex::default(),
            current: Mutex::default(),
        }
    }

    pub fn close(&self) {
        let _lock = self.commit.lock();
        self.control.close();
    }

    pub fn forget(&self) {
        let _lock = self.commit.lock();
        self.control.close();
        let _ = self.cache.clear();
    }

    fn denied(&self) -> Result<(), Error> {
        let _lock = self.commit.lock().map_err(|_| Error::Local)?;
        if self.control.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Canceled);
        }
        self.control.close();
        self.cache.clear().map_err(|_| Error::Local)
    }

    fn store(&self, snapshot: &mut Snapshot) -> Result<(), Error> {
        let staged = loop {
            match self.cache.stage(snapshot) {
                Err(e) if e.kind() == std::io::ErrorKind::FileTooLarge && snapshot.texts.len() > 1 => {
                    let Some((id, _)) = snapshot.texts.iter().min_by_key(|(_, v)| v.opened) else {
                        return Err(Error::Local);
                    };
                    snapshot.texts.remove(&id.clone());
                }
                other => break other,
            }
        };
        let _guard = self.commit.lock().map_err(|_| Error::Local)?;
        if self.control.closed.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Canceled);
        }
        if staged.and_then(|file| self.cache.commit(file)).is_err() {
            // Старые права после неудачной записи больше нельзя считать действующими.
            let _ = self.cache.clear();
            return Err(Error::Local);
        }
        Ok(())
    }

    /// # Errors
    /// Смена профиля, отказ в доступе, ошибка записи или некорректный ответ.
    pub fn update(&self, token: &str, open: Option<&str>, force: bool) -> Result<Update, Error> {
        let mut state = self.current.lock().map_err(|_| Error::Local)?;
        let dir = self.root.join("meeting-keys");
        let source = connect(&self.root, &dir, &self.base, token, &self.account, &self.control)?;
        if source.device != self.device {
            return Err(Error::Local);
        }
        let previous = state.get_or_insert_with(|| {
            let mut data = self.cache.load::<Snapshot>().unwrap_or_default();
            data.texts.retain(|_, t| t.text.validate().is_ok());
            data.prune();
            Arc::new(data)
        });
        let mut next = (**previous).clone();
        let now = chrono::Utc::now().timestamp_millis();
        let full = force || !(0..300_000).contains(&now.saturating_sub(next.checked_ms));
        let synced = sync::reconcile(&source, &mut next, full);
        source.client.check()?;
        let mut text_error = false;
        let mut notices = Vec::new();
        let offline = matches!(synced, Err(Error::Api(ApiError::Unavailable)));
        if let Err(e) = synced {
            if !offline {
                if matches!(e, Error::Api(ApiError::Unauthorized | ApiError::Rejected)) {
                    *state = None;
                    self.denied()?;
                }
                return Err(e);
            }
        } else {
            next.synced_ms = now;
            if let Err(Error::Api(ApiError::Unauthorized)) = source.refresh_revisions(&next.rows) {
                *state = None;
                self.denied()?;
                return Err(Error::Api(ApiError::Unauthorized));
            }
            if full {
                next.checked_ms = now;
            }
            notices = next.notices(previous.synced_ms == 0);
            if let Some(id) = open {
                match next.open(&source, id) {
                    Ok(()) => (),
                    Err(Error::Api(ApiError::Unauthorized)) => {
                        *state = None;
                        self.denied()?;
                        return Err(Error::Api(ApiError::Unauthorized));
                    }
                    Err(Error::Api(ApiError::Rejected)) => {
                        next.rows.remove(id);
                        next.prune();
                        next.cursor.clear();
                    }
                    Err(Error::Canceled) => return Err(Error::Canceled),
                    Err(_) => text_error = true,
                }
            }
        }
        source.client.check()?;
        if next.cursor != previous.cursor
            || next.texts.len() != previous.texts.len()
            || next.rows != previous.rows
            || next.checked_ms != previous.checked_ms
            || !notices.is_empty()
        {
            if let Err(e) = self.store(&mut next) {
                *state = None;
                return Err(e);
            }
        }
        let snapshot = Arc::new(next);
        *previous = snapshot.clone();
        Ok(Update {
            snapshot,
            notices,
            offline,
            text_error,
        })
    }
}

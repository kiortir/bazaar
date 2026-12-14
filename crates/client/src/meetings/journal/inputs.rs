//! Закрытые записи текущего профиля с подтверждением приёма финала.
//! Вторая отметка позволяет повторить запрос, если ответ не дошёл.

use kiotalk_publication::meeting::{Input, Receipt, State};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

use super::{Entry, Journal};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Marker {
    #[serde(default = "first")]
    pub revision: u32,
    pub input: Input,
    pub stamp: String,
    pub job_id: Option<String>,
}

fn first() -> u32 {
    1
}

pub(crate) struct Candidate {
    pub entry: Entry,
    pub meeting: String,
    pub marker: Option<Marker>,
}

impl Candidate {
    pub(crate) fn server(&self) -> &str {
        &self.entry.server_id
    }
    pub(crate) fn id(&self) -> &str {
        &self.entry.recording_id
    }
    pub(crate) fn folder(&self) -> &Path {
        &self.entry.folder
    }
    pub(crate) fn matches_room(&self, room: &str) -> bool {
        room == format!("{}-{}", self.entry.server_id, self.entry.room_id)
    }
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    const LIMIT: u64 = 16_384;
    let mut buf = Vec::new();
    fs::File::open(path).ok()?.take(LIMIT + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > LIMIT {
        return None;
    }
    serde_json::from_slice(&buf).ok()
}

pub(super) fn delivered(path: &Path, entry: &Entry) -> bool {
    let ack = path.with_extension("ack");
    if !ack.is_file() {
        return false;
    }
    !entry
        .restored_for
        .as_ref()
        .is_some_and(|id| read::<Receipt>(&ack).is_some_and(|r| r.state == State::Incomplete && r.meeting_id == *id))
}

impl Journal {
    /// Сбой до ответа службы оставляет в журнале одну и ту же проверенную копию.
    pub(crate) fn restore_meeting(
        &self,
        account: &str,
        meeting: &str,
        recording: &str,
        parent: &Path,
        cancel: &AtomicBool,
    ) -> io::Result<PathBuf> {
        use kiotalk_core::recording::{local::Import, seal};
        let path = self.directory.join(format!("{recording}.json"));
        if path.parent() != Some(self.directory.as_path()) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut entry = self.read(&path)?;
        let ack = path.with_extension("ack");
        if !entry.shared
            || entry.room_sid.is_none()
            || (ack.try_exists()?
                && !read::<Receipt>(&ack).is_some_and(|r| {
                    r.state == State::Incomplete
                        && r.meeting_id == meeting
                        && r.author_id == account
                        && r.policy_version == 1
                }))
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if let Some(id) = &entry.restored_for {
            if id != meeting || seal::open(&entry.folder)?.recording_id != recording {
                return Err(io::ErrorKind::InvalidData.into());
            }
            return Ok(entry.folder);
        }
        let room = format!("{}-{}", entry.server_id, entry.room_id);
        let draft = Import::registered(&entry.folder, recording, &room)?;
        if !draft.manifest().participants.iter().any(|p| p.identity == account) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let dir = tempfile::Builder::new().prefix("Восстановлено-").tempdir_in(parent)?;
        draft.restore(dir.path(), cancel)?;
        if cancel.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        dir.path().clone_into(&mut entry.folder);
        entry.restored_for = Some(meeting.to_owned());
        self.mark(
            recording,
            "json",
            &serde_json::to_vec(&entry).map_err(io::Error::other)?,
        )?;
        Ok(dir.keep())
    }

    pub(crate) fn pending_result(&self, entry: &Candidate) -> io::Result<Option<Vec<u8>>> {
        const LIMIT: u64 = 48 * 1024 * 1024;
        let path = self.directory.join(format!("{}.result", entry.id()));
        let mut bytes = Vec::new();
        match fs::File::open(path) {
            Ok(file) => {
                file.take(LIMIT + 1).read_to_end(&mut bytes)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        if bytes.len() as u64 > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(bytes))
    }

    pub(crate) fn cache_result(&self, entry: &Candidate, body: &[u8]) -> io::Result<()> {
        self.mark(entry.id(), "result", body)
    }

    pub(crate) fn clear_result(
        &self,
        entry: &Candidate,
        receipt: Option<&kiotalk_publication::Receipt>,
    ) -> io::Result<()> {
        if let Some(receipt) = receipt {
            self.mark(
                entry.id(),
                "published",
                &serde_json::to_vec(receipt).map_err(io::Error::other)?,
            )?;
        }
        fs::remove_file(self.directory.join(format!("{}.result", entry.id())))
    }

    pub(crate) fn inputs(&self, account: &str) -> io::Result<Vec<Candidate>> {
        self.candidates(account, false)
    }

    /// После публикации оригинал доступен автору, но заново в очередь не попадает.
    pub(crate) fn originals(&self, account: &str) -> io::Result<Vec<Candidate>> {
        self.candidates(account, true)
    }

    fn candidates(&self, account: &str, include_published: bool) -> io::Result<Vec<Candidate>> {
        let files = match fs::read_dir(&self.directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        let mut items = Vec::new();
        for file in files {
            let file = file?;
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "ack") || !file.file_type()?.is_file() {
                continue;
            }
            let Some(receipt) = read::<Receipt>(&path) else {
                continue;
            };
            if receipt.author_id != account
                || receipt.policy_version != 1
                || !matches!(receipt.state, State::Preparing | State::Verifying | State::Queued)
            {
                continue;
            }
            let Ok(entry) = self.read(&path.with_extension("json")) else {
                continue;
            };
            if !entry.shared || entry.room_sid.is_none() {
                continue;
            }
            let marker = read::<Marker>(&path.with_extension("job"))
                .filter(|m| m.input.recording_id == entry.recording_id && m.input.meeting_id == receipt.meeting_id);
            if !include_published
                && read::<kiotalk_publication::Receipt>(&path.with_extension("published")).is_some_and(|done| {
                    done.meeting_id == receipt.meeting_id
                        && done.revision >= u64::from(marker.as_ref().map_or(1, |m| m.revision))
                })
            {
                continue;
            }
            items.push(Candidate {
                entry,
                meeting: receipt.meeting_id,
                marker,
            });
        }
        // Уже зарегистрированные копии продлеваем до долгой подготовки новых.
        items.sort_by_key(|item| item.marker.as_ref().is_none_or(|m| m.job_id.is_none()));
        Ok(items)
    }

    pub(crate) fn save_job(&self, entry: &Candidate, marker: &Marker) -> io::Result<()> {
        self.mark(
            entry.id(),
            "job",
            &serde_json::to_vec(marker).map_err(io::Error::other)?,
        )
    }
}

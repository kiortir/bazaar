//! Ключ запроса воспроизводится из встречи, ожидаемой версии и номера
//! неудачной попытки. Потерянный ответ не запускает ещё одну обработку.
use super::{ApiError, Author, Command, Error, remote::Peer, valid_segment};
use crate::{
    api::devices::inputs::stamp,
    meetings::journal::inputs::{Candidate, Marker},
};
use kiotalk_publication::{
    history::Meeting,
    meeting::{Queued, Retry, RetryMode, Source},
};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

impl Peer<'_> {
    /// # Errors
    /// Запрос отклонён, поменялась версия, недоступна служба или журнал.
    pub fn retry(&self, meeting: &str, expected: u32, action: RetryMode) -> Result<Queued, Error> {
        if !valid_segment(meeting) || expected == 0 {
            return Err(Error::Local);
        }
        let api = self.session()?;
        let key = serde_json::to_vec(&("kiotalk/retry/v1", meeting, expected, action)).map_err(|_| Error::Local)?;
        let r = Retry {
            meeting_id: meeting.into(),
            expected_revision: expected,
            action,
            command_id: format!("{:x}", Sha256::digest(key)),
        };
        let send = || api.client.change::<Queued>(api.dir, Command::Retry(r.clone()));
        let job = match send() {
            Err(Error::Api(ApiError::Unavailable)) => send()?,
            other => other?,
        };
        let wanted = match action {
            RetryMode::Rerun => expected.checked_add(1).ok_or(Error::Local)?,
            RetryMode::Resume { .. } => expected,
        };
        if job.meeting_id != meeting || job.revision != wanted || !valid_segment(&job.job_id) {
            return Err(Error::Api(ApiError::BadResponse));
        }
        if let Some(entry) = api
            .journal
            .originals(api.client.account)
            .map_err(|_| Error::Local)?
            .into_iter()
            .find(|e| e.meeting == meeting)
        {
            api.note_revision(&entry, &job)?;
        }
        Ok(job)
    }
}

impl Author<'_> {
    fn note_revision(&self, entry: &Candidate, job: &Queued) -> Result<(), Error> {
        let Some(marker) = entry.marker.as_ref() else {
            return Ok(());
        };
        if entry.meeting != job.meeting_id
            || entry.id() != job.recording_id
            || marker.input.input_hash != job.input_hash
            || !valid_segment(&job.job_id)
        {
            return Err(Error::Conflict);
        }
        if marker.revision >= job.revision {
            return Ok(());
        }
        self.client.check()?;
        self.journal
            .save_job(
                entry,
                &Marker {
                    revision: job.revision,
                    job_id: Some(job.job_id.clone()),
                    stamp: marker.stamp.clone(),
                    input: marker.input.clone(),
                },
            )
            .map_err(|_| Error::Local)
    }

    /// Если автор нажал кнопку на другом компьютере, исходный узнаёт об этом из истории.
    pub(super) fn refresh_revisions(&self, rows: &HashMap<String, Meeting>) -> Result<(), Error> {
        let pending = |m: &Meeting| {
            m.author.account_id == self.client.account
                && m.version.is_some()
                && matches!(m.state.as_str(), "waiting_source" | "queued" | "offered")
        };
        if !rows.values().any(pending) {
            return Ok(());
        }
        for entry in self.journal.originals(self.client.account).map_err(|_| Error::Local)? {
            let Some(m) = rows.get(&entry.meeting).filter(|m| pending(m)) else {
                continue;
            };
            let Some(marker) = entry.marker.as_ref() else { continue };
            if m.version.as_ref().is_none_or(|v| v.revision < marker.revision) {
                continue;
            }
            let available = stamp(&entry).is_ok_and(|(_, stamp)| stamp == marker.stamp);
            let source = Source {
                meeting_id: entry.meeting.clone(),
                device_id: self.device.clone(),
                input_hash: marker.input.input_hash.clone(),
                available,
            };
            let job = self.client.change(self.dir, Command::Source(source))?;
            self.note_revision(&entry, &job)?;
        }
        Ok(())
    }
}

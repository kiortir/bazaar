//! Подготовка общей записи на исходном устройстве. Сначала запрашиваем
//! подтверждённый состав. FLAC и список дорожек остаются на этом компьютере.

use kiotalk_asr::bundle::Bundle;
use kiotalk_core::recording::{manifest::Manifest, seal};
use kiotalk_publication::meeting::{Input, InputPermit, Queued, Source};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs,
};

use super::{
    ApiError, AtomicBool, Client, Command, Error, Path, TIMEOUT, decode, keys, supported, sync::valid_segment,
};
use crate::meetings::journal::{
    Journal,
    inputs::{Candidate, Marker},
};

/// Сигнал об изменении файлов между продлениями. Не заменяет проверку
/// хеша комплекта перед фактической передачей или распознаванием.
pub(crate) fn stamp(entry: &Candidate) -> Result<(Manifest, String), Error> {
    let manifest = seal::open(entry.folder()).map_err(|_| Error::Local)?;
    if manifest.recording_id != entry.id() || !entry.matches_room(&manifest.room) {
        return Err(Error::Local);
    }
    let mut hash = Sha256::new();
    hash.update(serde_json::to_vec(&manifest).map_err(|_| Error::Local)?);
    for track in &manifest.participants {
        let time = fs::metadata(entry.folder().join(&track.file))
            .and_then(|info| info.modified())
            .map_err(|_| Error::Local)?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::Local)?;
        hash.update(time.as_nanos().to_le_bytes());
    }
    Ok((manifest, format!("{:x}", hash.finalize())))
}

struct Author<'a> {
    client: Client<'a>,
    journal: Journal,
    keys: &'a Path,
    device: String,
}

impl Author<'_> {
    fn source(&self, entry: &Candidate, marker: &Marker, available: bool) -> Result<(), Error> {
        let cmd = Source {
            meeting_id: entry.meeting.clone(),
            device_id: self.device.clone(),
            input_hash: marker.input.input_hash.clone(),
            available,
        };
        let job: Queued = self.client.change(self.keys, Command::Source(cmd))?;
        if !matches_job(&job, &marker.input)
            || job.revision < marker.revision
            || (job.revision == marker.revision && marker.job_id.as_ref() != Some(&job.job_id))
        {
            return Err(Error::Api(ApiError::BadResponse));
        }
        if job.revision > marker.revision {
            self.journal
                .save_job(
                    entry,
                    &Marker {
                        revision: job.revision,
                        job_id: Some(job.job_id),
                        stamp: marker.stamp.clone(),
                        input: marker.input.clone(),
                    },
                )
                .map_err(|_| Error::Local)?;
        }
        Ok(())
    }

    fn prepare(
        &self,
        entry: &Candidate,
        manifest: &Manifest,
        current: String,
        damaged: &mut HashMap<String, String>,
    ) -> Result<(), Error> {
        let path = format!("/api/v1/meetings/{}/input", entry.meeting);
        let Some(permit): Option<InputPermit> = decode(self.client.request("GET", &path)?.call())? else {
            return Ok(());
        };
        self.client.check()?;
        let accounts: HashSet<_> = permit.accounts.into_iter().collect();
        if permit.meeting_id != entry.meeting
            || permit.recording_id != entry.id()
            || permit.device_id != self.device
            || permit.duration_ms != manifest.duration_ms
            || permit.roster_version == 0
            || !accounts.contains(self.client.account)
            || manifest
                .participants
                .iter()
                .any(|track| !accounts.contains(&track.identity))
        {
            return Err(Error::Api(ApiError::BadResponse));
        }
        let input = if let Some(prior) = entry.marker.as_ref().filter(|m| m.stamp == current) {
            Input {
                roster_version: permit.roster_version,
                ..prior.input.clone()
            }
        } else {
            let (verified, bundle) = Bundle::describe(entry.folder(), &accounts, self.client.canceled)
                .map_err(|_| self.client.check().err().unwrap_or(Error::Local))?;
            self.client.check()?;
            if verified.recording_id != entry.id()
                || verified.duration_ms != permit.duration_ms
                || stamp(entry)?.1 != current
            {
                return Err(Error::Local);
            }
            Input {
                meeting_id: entry.meeting.clone(),
                recording_id: entry.id().into(),
                input_hash: bundle.input_hash().map_err(|_| Error::Local)?,
                tracks: u32::try_from(bundle.tracks.len()).map_err(|_| Error::Local)?,
                bytes: bundle.tracks.iter().map(|t| t.bytes).sum(),
                format_version: bundle.format_version,
                roster_version: permit.roster_version,
            }
        };
        if entry
            .marker
            .as_ref()
            .is_some_and(|m| m.input.input_hash != input.input_hash)
        {
            // Не перекодируем испорченный многочасовой WAV при каждом продлении.
            damaged.insert(entry.id().to_owned(), current);
            return Err(Error::Conflict);
        }
        let mut marker = Marker {
            revision: entry.marker.as_ref().map_or(1, |m| m.revision),
            input,
            stamp: current,
            job_id: None,
        };
        self.journal.save_job(entry, &marker).map_err(|_| Error::Local)?;
        let job: Queued = self.client.change(self.keys, Command::Input(marker.input.clone()))?;
        self.client.check()?;
        if !matches_job(&job, &marker.input) {
            return Err(Error::Api(ApiError::BadResponse));
        }
        marker.revision = job.revision;
        marker.job_id = Some(job.job_id);
        self.journal.save_job(entry, &marker).map_err(|_| Error::Local)
    }
}

fn matches_job(job: &Queued, input: &Input) -> bool {
    valid_segment(&job.job_id)
        && job.meeting_id == input.meeting_id
        && job.recording_id == input.recording_id
        && job.input_hash == input.input_hash
        && job.revision > 0
}

/// Отказ в правах не повторяем до новой сессии. Исчезнувшую копию
/// снимаем один раз и разрешаем заново после восстановления файлов.
#[derive(Default)]
pub struct Inputs {
    damaged: HashMap<String, String>,
    denied: HashSet<(String, u32)>,
    withdrawn: HashSet<String>,
}

impl Inputs {
    fn update(&mut self, author: &Author<'_>, entry: &Candidate) -> Result<(), Error> {
        if self
            .denied
            .contains(&(entry.id().to_owned(), entry.marker.as_ref().map_or(1, |m| m.revision)))
            || !valid_segment(&entry.meeting)
        {
            return Ok(());
        }
        let current = stamp(entry);
        if let Some(marker) = entry.marker.as_ref().filter(|m| m.job_id.is_some()) {
            if current.as_ref().is_ok_and(|(_, stamp)| *stamp == marker.stamp) {
                author.source(entry, marker, true)?;
                self.withdrawn.remove(entry.id());
                return Ok(());
            }
            if !self.withdrawn.contains(entry.id()) {
                author.source(entry, marker, false)?;
                self.withdrawn.insert(entry.id().to_owned());
            }
        }
        if let Ok((manifest, stamp)) = current
            && self.damaged.get(entry.id()) != Some(&stamp)
        {
            author.prepare(entry, &manifest, stamp, &mut self.damaged)?;
        }
        Ok(())
    }

    /// Один проход по журналу в блокирующем потоке. Вызывается вне звонка.
    /// # Errors
    /// Недоступен профиль, служба или данные, либо обработка отменена.
    pub fn poll(
        &mut self,
        root: &Path,
        base: &str,
        token: &str,
        account: &str,
        canceled: &AtomicBool,
    ) -> Result<(), Error> {
        let base = base.trim_end_matches('/');
        if !supported(base) {
            return Ok(());
        }
        let journal = Journal::new(&root.join("meetings"), base, account);
        let entries = journal.inputs(account).map_err(|_| Error::Local)?;
        if entries.is_empty() {
            return Ok(());
        }
        let dir = root.join("meeting-keys");
        let client = Client {
            agent: ureq::AgentBuilder::new().timeout(TIMEOUT).redirects(0).build(),
            base,
            account,
            token,
            canceled,
        };
        client.check()?;
        let device = keys::open(&dir, base, account, false)
            .map_err(|_| Error::Local)?
            .public()
            .device_id();
        let author = Author {
            client,
            journal,
            keys: &dir,
            device,
        };
        let mut failure = None;
        for entry in &entries {
            author.client.check()?;
            match self.update(&author, entry) {
                Ok(()) => (),
                Err(e @ (Error::Canceled | Error::Api(ApiError::Unauthorized | ApiError::Unavailable))) => {
                    return Err(e);
                }
                Err(Error::Api(ApiError::Rejected)) => {
                    self.denied
                        .insert((entry.id().to_owned(), entry.marker.as_ref().map_or(1, |m| m.revision)));
                }
                Err(e) => failure = Some(e),
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

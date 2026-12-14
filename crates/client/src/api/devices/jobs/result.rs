//! Журнал содержит только готовое зашифрованное тело. При потере ответа
//! повтор подписывается новым вызовом, тело и ключ повтора остаются прежними.

use super::{
    ApiError, Assignment, Author, Candidate, Command, Error, HashSet, Transcript, decode, keys, valid_segment,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use kiotalk_publication::{Publication, Receipt, Recipients, job::Stage, registration::Challenge};
use sha2::{Digest, Sha256};

impl Author<'_> {
    pub(super) fn signed(&self, command: Command) -> Result<ureq::Request, Error> {
        let challenge: Challenge = decode(self.client.request("POST", "/api/v1/devices/challenges")?.call())?;
        self.client.check()?;
        let (method, path) = command.route();
        let signed = keys::open(self.dir, self.client.base, self.client.account, false)
            .map_err(|_| Error::Local)?
            .sign(self.client.base, self.client.account, challenge, command)
            .map_err(|_| Error::Local)?;
        let proof = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&signed).map_err(|_| Error::Local)?);
        Ok(self.client.request(method, &path)?.set("X-Kiotalk-Command", &proof))
    }

    fn encrypt(&self, entry: &Candidate, job: &Assignment, text: &Transcript) -> Result<Vec<u8>, Error> {
        let cmd = Command::Recipients {
            job_id: job.job_id.clone(),
            fence: job.fence,
        };
        let recipients: Recipients = decode(self.signed(cmd)?.call())?;
        let permit = self.confirm(entry)?;
        let h = &recipients.assignment.header;
        let roster = &recipients.roster;
        let accounts: HashSet<_> = permit.accounts.iter().collect();
        if h.job_id != job.job_id
            || i64::try_from(h.fence) != Ok(job.fence)
            || h.device_id != self.device
            || h.roster_version != u64::from(permit.roster_version)
            || !roster.present.iter().all(|a| accounts.contains(a))
            || !roster.members.iter().all(|a| accounts.contains(a))
            || !roster.active.iter().all(|d| accounts.contains(&d.account_id))
        {
            return Err(Error::Conflict);
        }
        self.client.check()?;
        let author = keys::open(self.dir, self.client.base, self.client.account, false)
            .map_err(|_| Error::Local)?
            .for_team(job.server_id.clone(), self.client.account.to_owned());
        let result = author
            .publish(&recipients.assignment, roster, text)
            .map_err(|_| Error::Conflict)?;
        serde_json::to_vec(&result).map_err(|_| Error::Local)
    }

    pub(super) fn commit(&self, entry: &Candidate, body: &[u8]) -> Result<(), Error> {
        let p: Publication = serde_json::from_slice(body).map_err(|_| Error::Local)?;
        let h = &p.header;
        if !valid_segment(&h.job_id)
            || h.device_id != self.device
            || h.performer_id != self.client.account
            || h.meeting_id != entry.meeting
            || h.recording_id != entry.id()
            || h.server_id != entry.server()
            || !entry.marker.as_ref().is_some_and(|m| {
                u64::from(m.revision) == h.revision
                    && m.job_id.as_ref() == Some(&h.job_id)
                    && m.input.input_hash == h.input_hash
            })
        {
            return Err(Error::Local);
        }
        let receipt = match self.submit(body, &p) {
            Err(Error::Conflict) => {
                self.journal.clear_result(entry, None).map_err(|_| Error::Local)?;
                return Err(Error::Conflict);
            }
            result => result?,
        };
        self.journal
            .clear_result(entry, Some(&receipt))
            .map_err(|_| Error::Local)
    }

    pub(super) fn submit(&self, body: &[u8], p: &Publication) -> Result<Receipt, Error> {
        let h = &p.header;
        let hash = format!("{:x}", Sha256::digest(body));
        let request = self
            .signed(Command::Publish {
                job_id: h.job_id.clone(),
                command_id: hash.clone(),
                body_sha256: hash.clone(),
            })?
            .set("Idempotency-Key", &hash)
            .set("Content-Type", "application/json");
        let receipt: Receipt = decode(request.send_bytes(body))?;
        if receipt.meeting_id != h.meeting_id || receipt.revision != h.revision || receipt.digest != p.digest {
            return Err(Error::Api(ApiError::BadResponse));
        }
        Ok(receipt)
    }

    pub(super) fn publish(&self, entry: &Candidate, job: &Assignment, text: &Transcript) -> Result<(), Error> {
        for attempt in 0..2 {
            self.heartbeat(job, Stage::Publishing, 0, 1)?;
            let body = self.encrypt(entry, job, text)?;
            self.client.check()?;
            self.journal.cache_result(entry, &body).map_err(|_| Error::Local)?;
            match self.commit(entry, &body) {
                Err(Error::Conflict) if attempt == 0 => (),
                outcome => return outcome,
            }
        }
        Err(Error::Conflict)
    }
}

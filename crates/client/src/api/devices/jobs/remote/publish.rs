//! Вне состава встречи исполнитель не получит конверт даже для своей публикации.
use super::{ApiError, Command, Error, Stage, Task, Transcript, decode, keys};
use kiotalk_publication::Recipients;

impl Task<'_> {
    pub(super) fn publish(&self, text: &Transcript) -> Result<(), Error> {
        let job = &self.job;
        let api = &self.api;
        for retry in 0..2 {
            api.heartbeat(job, Stage::Publishing, 0, 1)?;
            let cmd = Command::Recipients {
                job_id: job.job_id.clone(),
                fence: job.fence,
            };
            let recipients: Recipients = decode(api.signed(cmd)?.call())?;
            let roster = &recipients.roster;
            let a = &recipients.assignment;
            let h = &a.header;
            if h.job_id != job.job_id
                || h.device_id != api.device
                || h.fence != self.pair.fence
                || h.server_id != job.server_id
                || h.meeting_id != job.meeting_id
                || h.revision != self.pair.revision
                || h.recording_id != job.recording_id
                || h.input_hash != job.input_hash
                || h.performer_id != api.client.account
                || !roster.present.iter().all(|id| job.speakers.contains_key(id))
                || !roster
                    .members
                    .iter()
                    .all(|id| id == api.client.account || job.speakers.contains_key(id))
                || !roster
                    .active
                    .iter()
                    .all(|d| d == &a.performer || job.speakers.contains_key(&d.account_id))
            {
                return Err(Error::Conflict);
            }
            api.client.check()?;
            let device = keys::open(api.dir, api.client.base, api.client.account, false)
                .map_err(|_| Error::Local)?
                .for_team(job.server_id.clone(), api.client.account.to_owned());
            let encrypted = device.publish(a, roster, text).map_err(|_| Error::Conflict)?;
            let bytes = serde_json::to_vec(&encrypted).map_err(|_| Error::Local)?;
            let mut outcome = api.submit(&bytes, &encrypted);
            if matches!(outcome, Err(Error::Api(ApiError::Unavailable))) {
                // Тот же шифротекст и ключ повтора при потере квитанции.
                outcome = api.submit(&bytes, &encrypted);
            }
            match outcome {
                Err(Error::Conflict) if retry == 0 => (),
                result => return result.map(|_| ()),
            }
        }
        Err(Error::Conflict)
    }
}

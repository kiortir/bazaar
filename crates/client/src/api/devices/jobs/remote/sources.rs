//! Сохранённая копия может отдавать только проверенный вход распознавания.
//! Объявление относится к одному разрешению и прекращается после одной передачи.
use super::{Bundle, Control, Error, Handle, Ordering, Origin, Peer, Prepared, Step, Upload, payload::wav};
use kiotalk_core::recording::original;
use kiotalk_publication::{meeting::AudioPermit, transfer::Download};

impl Peer<'_> {
    /// # Errors
    /// Скачивание ещё не подтверждено или нет прав автора.
    pub fn permit_source(&self, meeting: &str, grant: &str, allowed: bool) -> Result<Vec<AudioPermit>, Error> {
        let item = self
            .originals(meeting)?
            .into_iter()
            .find(|p| p.grant_id == grant && p.saved && p.account_id != self.account)
            .ok_or(Error::Conflict)?;
        self.change_download(&item, Download::AllowSource { allowed })?;
        self.originals(meeting)
    }

    /// # Errors
    /// Нужно отдельное разрешение автора, полная сохранённая запись и точное
    /// совпадение обоих отпечатков. Отпечаток FLAC сверяется службой при опросе.
    pub fn prepare_copy(&self, meeting: &str, permission: &str) -> Result<Prepared<'_>, Error> {
        let item = self
            .originals(meeting)?
            .into_iter()
            .find(|p| p.account_id == self.account && p.saved && p.source_permission.as_deref() == Some(permission))
            .ok_or(Error::Conflict)?;
        let api = self.session()?;
        let folder = wav::location(self.root, self.base, self.account, meeting);
        let cancel = &self.control.cancel;
        let (manifest, fp) = original::inspect(&folder, &item.original.recording_id, cancel, |_, _| {})
            .map_err(|_| api.client.check().err().unwrap_or(Error::Local))?;
        if fp.sha256 != item.original.wav_sha256 || fp.bytes != item.original.bytes {
            return Err(Error::Conflict);
        }
        let accounts = manifest.participants.iter().map(|p| p.identity.clone()).collect();
        let (_, bundle) = Bundle::prepare_until(&folder, &accounts, cancel)
            .map_err(|_| api.client.check().err().unwrap_or(Error::Local))?;
        Ok(Prepared {
            peer: self,
            origin: Origin::Copy {
                permit: Box::new(item),
                permission: permission.into(),
            },
            meeting: meeting.into(),
            hash: bundle.input_hash().map_err(|_| Error::Local)?,
            device: api.device,
            upload: Some(Upload::new(bundle).map_err(|_| Error::Local)?),
        })
    }

    pub(crate) fn share_copy(&self, meeting: &str, permission: &str, runtime: &Handle) -> Result<Step, Error> {
        self.control.set(Step::Preparing);
        let prepared = self.prepare_copy(meeting, permission)?;
        let Origin::Copy { permit, .. } = &prepared.origin else {
            return Err(Error::Conflict);
        };
        let item = permit.clone();
        let result = self.wait_and_send(prepared, runtime);
        if !self.control.closed.load(Ordering::Acquire) {
            let idle = Control::default();
            let peer = Peer::new(self.root, self.base, self.token, self.account, &idle);
            let _ = peer.change_download(
                &item,
                Download::WithdrawSource {
                    permission_id: permission.into(),
                },
            );
        }
        result
    }
}

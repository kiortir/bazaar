//! Независимая прямая выдача WAV. Доступ проверяется по активной выдаче
//! и устройствам. Выполняется в блокирующем потоке вне звонка.
use super::{
    ApiError, Command, Error, Handle, Ordering, Peer, PeerConnectionFactory, Request, Step, decode, payload,
    valid_segment,
};
use crate::transfer::payload::wav;
use kiotalk_publication::{
    meeting::AudioPermit,
    transfer::{Download, Purpose},
};
use std::path::PathBuf;

fn failed(error: payload::Error) -> Error {
    match error {
        payload::Error::Cancelled => Error::Canceled,
        payload::Error::Denied | payload::Error::Corrupt | payload::Error::Inventory => Error::Conflict,
        payload::Error::Interrupted => Error::Api(ApiError::Unavailable),
        _ => Error::Local,
    }
}

fn matching(item: &AudioPermit, pair: &Request) -> bool {
    matches!(&pair.purpose,Purpose::Original{grant_id,download_id} if item.grant_id==*grant_id && download_id.len()==64)
        && !item.saved
        && pair.meeting_id == item.meeting_id
        && pair.input_hash == item.original.wav_sha256
        && pair.source_device_id == item.source_device_id
        && pair.job_id.is_empty()
        && pair.fence == 0
        && pair.revision == 0
}

impl Peer<'_> {
    /// # Errors
    /// Источник отключён, нет прав либо запись изменилась.
    pub fn send_pending_original(&self, runtime: &Handle) -> Result<Step, Error> {
        let api = self.session()?;
        let waiting: Vec<Request> = decode(api.signed(Command::Downloads)?.call())?;
        let Some(pair) = waiting.first() else {
            return Ok(Step::Empty);
        };
        if pair.source_device_id != api.device {
            return Err(Error::Conflict);
        }
        let item = self
            .originals(&pair.meeting_id)?
            .into_iter()
            .find(|item| matching(item, pair))
            .ok_or(Error::Conflict)?;
        let entry = api
            .journal
            .originals(self.account)
            .map_err(|_| Error::Local)?
            .into_iter()
            .find(|e| e.meeting == item.meeting_id && e.id() == item.original.recording_id)
            .ok_or(Error::Local)?;
        self.control.set(Step::Preparing);
        let source =
            wav::Source::inspect(entry.folder(), entry.id(), &pair.input_hash, &self.control.cancel).map_err(failed)?;
        api.client.check()?;
        let factory = PeerConnectionFactory::default();
        let mut retried = false;
        loop {
            let mut link = runtime.block_on(self.open(pair, &factory, None)).map_err(failed)?;
            let binding = link.permission().binding();
            if binding.target.account_id != item.account_id
                || binding.server_id != entry.server()
                || binding.bytes != item.original.bytes
            {
                return Err(Error::Conflict);
            }
            self.control.set(Step::Sending);
            let outcome = runtime.block_on(source.send(&mut link, &self.control.cancel));
            if !self.control.closed.load(Ordering::Acquire) {
                runtime.block_on(link.close());
            }

            if outcome == Err(payload::Error::Interrupted) && !retried {
                retried = true;
                std::thread::sleep(std::time::Duration::from_millis(500));
                continue;
            }
            outcome.map_err(failed)?;
            return Ok(Step::Sent);
        }
    }

    pub(super) fn change_download(&self, item: &AudioPermit, operation: Download) -> Result<Vec<Request>, Error> {
        let api = self.session()?;
        api.client.change(
            api.dir,
            Command::Download {
                meeting_id: item.meeting_id.clone(),
                grant_id: item.grant_id.clone(),
                operation,
            },
        )
    }

    /// Сохраняем в отдельный каталог профиля. Существующие файлы не заменяются.
    /// # Errors
    /// Исходник, служба или разрешение недоступны, передача отменена или нет места.
    pub fn download_original(&self, meeting: &str, grant: &str, runtime: &Handle) -> Result<PathBuf, Error> {
        if !valid_segment(meeting) || !valid_segment(grant) {
            return Err(Error::Local);
        }
        let dest = wav::location(self.root, self.base, self.account, meeting);
        if dest.try_exists().map_err(|_| Error::Local)? {
            return Err(Error::Local);
        }
        if dest.with_extension("pending").try_exists().map_err(|_| Error::Local)? && self.find_copy(meeting)?.is_some()
        {
            return Ok(dest);
        }
        let item = self
            .originals(meeting)?
            .into_iter()
            .find(|p| p.account_id == self.account && p.grant_id == grant && !p.saved)
            .ok_or(Error::Conflict)?;
        let devices = self.session()?;
        let mut offers = self.change_download(&item, Download::Begin)?;
        let pair = offers
            .pop()
            .filter(|p| offers.is_empty() && matching(&item, p) && p.target_device_id == devices.device)
            .ok_or(Error::Conflict)?;
        let Purpose::Original { download_id, .. } = &pair.purpose else {
            return Err(Error::Conflict);
        };
        let result = self.fetch_original(runtime, &item, &pair, download_id, &dest);
        if result.is_err() && !self.control.closed.load(Ordering::Acquire) && !dest.with_extension("pending").exists() {
            let idle = super::Control::default();
            let peer = Peer::new(self.root, self.base, self.token, self.account, &idle);
            let _ = peer.change_download(
                &item,
                Download::Cancel {
                    download_id: download_id.clone(),
                },
            );
        }
        result.map(|()| dest)
    }

    fn fetch_original(
        &self,
        runtime: &Handle,
        item: &AudioPermit,
        pair: &Request,
        download_id: &str,
        dest: &std::path::Path,
    ) -> Result<(), Error> {
        let factory = PeerConnectionFactory::default();
        let mut partial = None;
        let mut retried = false;
        let (mut link, staged) = loop {
            self.control.set(Step::Waiting);
            let mut link = runtime.block_on(self.open(pair, &factory, None)).map_err(failed)?;
            let binding = link.permission().binding();
            if binding.recording_id != item.original.recording_id
                || binding.bytes != item.original.bytes
                || binding.target.account_id != self.account
            {
                return Err(Error::Conflict);
            }
            self.control.set(Step::Receiving {
                saved: 0,
                total: binding.bytes,
            });
            match runtime.block_on(wav::fetch(
                &mut link,
                dest,
                &self.control.cancel,
                &self.control.received,
                &mut partial,
            )) {
                Ok(staged) => break (link, staged),
                Err(payload::Error::Interrupted) if !retried && !self.control.closed.load(Ordering::Acquire) => {
                    retried = true;
                    runtime.block_on(link.close());
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                Err(error) => {
                    if error == payload::Error::Space {
                        self.control.set(Step::Space);
                    }
                    return Err(failed(error));
                }
            }
        };
        link.permission().check().map_err(|_| Error::Conflict)?;
        let pending = staged.checkpoint(&item.grant_id, download_id).map_err(failed)?;
        self.save_copy(item, pending)?;
        if !self.control.closed.load(Ordering::Acquire) {
            let _ = runtime.block_on(wav::confirm(&mut link));
            runtime.block_on(link.close());
        }
        Ok(())
    }

    fn save_copy(&self, item: &AudioPermit, pending: wav::Pending) -> Result<(), Error> {
        let save = || {
            self.change_download(
                item,
                Download::Saved {
                    download_id: pending.download.clone(),
                },
            )
        };
        let reply = match save() {
            Err(Error::Api(ApiError::Unavailable)) => save(),
            other => other,
        };
        match reply {
            Ok(_) => pending.publish().map_err(failed),
            Err(e @ (Error::Conflict | Error::Api(ApiError::Rejected))) => {
                pending.discard().map_err(failed)?;
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    /// # Errors
    /// Копия повреждена или невозможно подтвердить прерванное сохранение.
    pub fn find_copy(&self, meeting: &str) -> Result<Option<PathBuf>, Error> {
        use kiotalk_core::recording::{original, seal};
        let dest = wav::location(self.root, self.base, self.account, meeting);
        if dest.try_exists().map_err(|_| Error::Local)? {
            seal::open(&dest).map_err(|_| Error::Local)?;
            return Ok(Some(dest));
        }
        if !dest.with_extension("pending").try_exists().map_err(|_| Error::Local)? {
            return Ok(None);
        }
        let pending = wav::Pending::open(&dest).map_err(failed)?;
        let Some(item) = self
            .originals(meeting)?
            .into_iter()
            .find(|p| p.account_id == self.account && p.grant_id == pending.grant)
        else {
            pending.discard().map_err(failed)?;
            return Ok(None);
        };
        let fp = original::fingerprint(&pending.folder, &item.original.recording_id, &self.control.cancel)
            .map_err(|_| Error::Local)?;
        if fp.sha256 != item.original.wav_sha256 || fp.bytes != item.original.bytes {
            return Err(Error::Conflict);
        }
        self.save_copy(&item, pending)?;
        Ok(Some(dest))
    }
}

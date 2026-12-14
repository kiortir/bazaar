//! Снимок очереди не резервирует записи. Каждое назначение сверяет ID,
//! версию и исходный номер попытки, даже если список давно открыт.
use super::{
    ApiError, Author, Code, Command, Error, Item, Mode, Presence, Profile, Reply, Step, Transcript, Work, decode,
    remote::Peer, valid_segment,
};
use kiotalk_publication::job::{Scope, Status};
use tokio::runtime::Handle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Finished(Step),
    Skipped(Status),
}

impl Author<'_> {
    fn announce(
        &self,
        server: &str,
        scope: Option<Scope>,
        direct: bool,
        available: bool,
    ) -> Result<Option<Item>, Error> {
        if !valid_segment(server) {
            return Err(Error::Local);
        }
        let command = Command::Presence(Presence {
            server_id: server.to_owned(),
            device_id: self.device.clone(),
            mode: if scope.is_some() { Mode::Auto } else { Mode::Manual },
            available,
            input_version: 1,
            self_test_passed: self.control.tested,
            source_recording_ids: Vec::new(),
            direct,
            scope,
        });
        let Reply::Presence { offer, .. } = self.client.change(self.dir, command)? else {
            return Err(Error::Api(ApiError::BadResponse));
        };
        if let Some(item) = &offer {
            if item.server_id != server || !scope.zip(item.details.as_ref()).is_some_and(|(s, d)| s.allows(d.role)) {
                return Err(Error::Conflict);
            }
        }
        Ok(offer)
    }

    fn skipped(&self, item: &Item) -> Result<Outcome, Error> {
        let path = format!("/api/v1/jobs?device_id={}&status_for={}", self.device, item.job_id);
        match decode(self.client.request("GET", &path)?.call()) {
            Ok(status) => Ok(Outcome::Skipped(status)),
            Err(Error::Api(ApiError::Rejected)) => Ok(Outcome::Skipped(Status::Changed)),
            Err(e) => Err(e),
        }
    }
}

impl Peer<'_> {
    /// # Errors
    /// Нет доступа к службе или ответ не соответствует протоколу.
    pub fn snapshot(&self, servers: &[String], direct: bool) -> Result<Vec<Item>, Error> {
        let api = self.session()?;
        if direct || api.control.tested {
            for server in servers {
                match api.announce(server, None, direct, true) {
                    Ok(_) | Err(Error::Api(ApiError::Rejected)) => (),
                    Err(e) => return Err(e),
                }
            }
        }
        let path = format!("/api/v1/jobs?device_id={}&details=true", api.device);
        let items: Vec<Item> = decode(api.client.request("GET", &path)?.call())?;
        Ok(items
            .into_iter()
            .filter(|item| {
                servers.contains(&item.server_id) && (direct || !item.recording_id.is_empty()) && valid_item(item)
            })
            .collect())
    }

    /// # Errors
    /// Отозвано право, недопустимое предложение или служба недоступна.
    pub fn automatic(&self, server: &str, scope: Scope, direct: bool) -> Result<Option<Item>, Error> {
        let item = self.session()?.announce(server, Some(scope), direct, true)?;
        if item
            .as_ref()
            .is_some_and(|i| !valid_item(i) || (!direct && i.recording_id.is_empty()))
        {
            return Err(Error::Conflict);
        }
        Ok(item)
    }

    /// Принять конкретное предложение на получение дорожек.
    /// # Errors
    /// Нет доступа, задание устарело или дорожки находятся на этом устройстве.
    pub fn take_offer(&self, item: &Item) -> Result<super::remote::Task<'_>, Error> {
        if !valid_item(item) || !item.recording_id.is_empty() {
            return Err(Error::Local);
        }
        let api = self.session()?;
        let job = api.assign(item, true, Mode::Auto)?;
        self.task(api, job)
    }

    pub(crate) fn withdraw(&self, server: &str) -> Result<(), Error> {
        self.session()?.announce(server, None, false, false).map(|_| ())
    }

    fn selected(&self, item: &Item) -> Result<Author<'_>, Error> {
        if !valid_item(item) {
            return Err(Error::Local);
        }
        let api = self.session()?;
        let _ = api.control.current.set(item.clone());
        if api.control.paused() {
            return Err(Error::Canceled);
        }
        Ok(api)
    }

    pub(crate) fn perform(
        &self,
        item: &Item,
        mode: Mode,
        profile: &Profile,
        runtime: &Handle,
    ) -> Result<Outcome, Error> {
        if !item.recording_id.is_empty() {
            return self.perform_local(item, mode, |work| work.recognize(profile));
        }
        let api = self.selected(item)?;
        if !profile
            .supports_stream(api.control.cancelled())
            .map_err(|_| Error::Local)?
        {
            return Ok(Outcome::Finished(Step::UpdateModule));
        }
        if mode == Mode::Manual {
            api.announce(&item.server_id, None, true, true)?;
        }
        let job = match api.assign(item, true, mode) {
            Ok(job) => job,
            Err(Error::Conflict) => return api.skipped(item),
            Err(e) => return Err(e),
        };
        self.task(api, job)?
            .process(runtime, None, |work| work.recognize(profile))
            .map(Outcome::Finished)
    }

    /// Обрабатывает ровно одну локальную запись из ранее полученного снимка.
    /// Запускает распознавание только после подтверждения назначения службой.
    ///
    /// # Errors
    /// Нет доступа к журналу, назначение отклонено или обработка прервана.
    pub fn perform_local(
        &self,
        item: &Item,
        mode: Mode,
        run: impl FnOnce(Work<'_>) -> Result<Transcript, Code> + Send,
    ) -> Result<Outcome, Error> {
        if item.recording_id.is_empty() {
            return Err(Error::Local);
        }
        let api = self.selected(item)?;
        if mode == Mode::Manual {
            api.announce(&item.server_id, None, false, true)?;
        }
        let entries = api.journal.inputs(api.client.account).map_err(|_| Error::Local)?;
        let Some(entry) = entries.iter().find(|e| {
            e.server() == item.server_id
                && e.id() == item.recording_id
                && e.meeting == item.meeting_id
                && e.marker.as_ref().is_some_and(|m| {
                    m.job_id.as_ref() == Some(&item.job_id)
                        && m.revision == item.revision
                        && m.input.input_hash == item.input_hash
                        && i64::try_from(m.input.bytes) == Ok(item.bytes)
                })
        }) else {
            return Ok(Outcome::Skipped(Status::WaitingSource));
        };
        if let Some(body) = api.journal.pending_result(entry).map_err(|_| Error::Local)? {
            api.commit(entry, &body)?;
            return Ok(Outcome::Finished(Step::Done));
        }
        // Диск с исходниками могли отключить после открытия списка. Не занимаем
        // задание и не прерываем пакет, если дорожки уже недоступны.
        if super::super::inputs::stamp(entry).is_err() {
            return Ok(Outcome::Skipped(Status::WaitingSource));
        }
        let permit = api.confirm(entry)?;
        let job = match api.assign(item, false, mode) {
            Ok(job) => job,
            Err(Error::Conflict) => return api.skipped(item),
            Err(e) => return Err(e),
        };
        api.complete(entry, &job, &permit, run).map(Outcome::Finished)
    }
}

fn valid_item(i: &Item) -> bool {
    valid_segment(&i.job_id)
        && valid_segment(&i.server_id)
        && i.details.is_some()
        && i.bytes > 0
        && (0..i64::MAX).contains(&i.fence)
        && i.revision > 0
        && i.input_hash.len() == 64
        && ((i.recording_id.is_empty() && i.meeting_id.is_empty())
            || (valid_segment(&i.recording_id) && valid_segment(&i.meeting_id)))
}

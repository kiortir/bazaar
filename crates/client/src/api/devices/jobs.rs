//! Ручное задание автора. Выбираем только локальную запись с подтверждённым
//! входом. Команды управления не содержат речи, файлов или локальных путей.
pub mod direct;
pub mod history;
pub mod originals;
pub mod queue;
pub mod read;
pub mod remote;
mod result;
mod retry;
mod run;

use super::{ApiError, Client, Error, decode, keys, supported, sync::valid_segment};
use crate::{
    meetings::journal::{Journal, inputs::Candidate},
    recognition::{Profile, Progress},
};
use kiotalk_asr::{bundle::Bundle, protocol::Code};
use kiotalk_core::{
    recording::manifest::Manifest,
    transcript::{Revision, Transcript},
};
use kiotalk_publication::{
    job::{Assignment, Claim, Item, Mode, Presence, Reason, Release, Reply},
    meeting::InputPermit,
    registration::Command,
};
use std::{
    collections::HashSet,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Searching,
    Waiting,
    Sending,
    Receiving { saved: u64, total: u64 },
    Sent,
    NoDirect,
    Space,
    UpdateModule,
    Preparing,
    Running(Progress),
    Publishing,
    Done,
    Empty,
    Failed,
    Cancelled,
    Unavailable,
    MissingModule,
}

#[derive(Default)]
pub struct Control {
    current: OnceLock<Item>,
    received: Arc<AtomicU64>,
    pause: AtomicBool,
    interrupt: AtomicBool,
    tested: bool,
    cancel: AtomicBool,
    closed: AtomicBool,
    step: Mutex<Option<Step>>,
}

impl Control {
    pub(crate) fn current(&self) -> Option<&Item> {
        self.current.get()
    }
    pub(crate) fn cancelled(&self) -> &AtomicBool {
        &self.cancel
    }
    pub(crate) fn new(tested: bool) -> Self {
        Self {
            tested,
            ..Self::default()
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
        self.interrupt.store(true, Ordering::Release);
    }

    pub(crate) fn pause(&self, value: bool) {
        self.pause.store(value, Ordering::Release);
        if value {
            self.interrupt.store(true, Ordering::Release);
        }
    }
    pub(crate) fn paused(&self) -> bool {
        self.pause.load(Ordering::Acquire)
    }
    pub(crate) fn stop_flag(&self) -> &AtomicBool {
        &self.interrupt
    }

    // Снять сигнал можно только перед новой попыткой текущей дорожки.
    pub(crate) fn checkpoint(&self) -> Result<(), Code> {
        loop {
            if self.cancel.load(Ordering::Acquire) {
                return Err(Code::Cancelled);
            }
            if !self.paused() {
                self.interrupt.store(false, Ordering::Release);
                if !self.paused() && !self.cancel.load(Ordering::Acquire) {
                    return Ok(());
                }
                self.interrupt.store(true, Ordering::Release);
            }
            std::thread::sleep(Duration::from_millis(75));
        }
    }
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.cancel();
    }
    #[must_use]
    pub fn step(&self) -> Step {
        match self.step.lock().ok().and_then(|v| *v).unwrap_or(Step::Searching) {
            Step::Receiving { total, .. } => Step::Receiving {
                saved: self.received.load(Ordering::Acquire),
                total,
            },
            step => step,
        }
    }
    fn set(&self, step: Step) {
        if let Ok(mut value) = self.step.lock() {
            *value = Some(step);
        }
    }
}

/// Полностью проверенный локальный вход. Исполнителю не передаём токен или ключи.
pub struct Work<'a> {
    control: &'a Control,
    pub manifest: Manifest,
    pub bundle: Bundle,
    pub revision: Revision,
    pub cancel: &'a AtomicBool,
    pub progress: &'a watch::Sender<Progress>,
}

impl Work<'_> {
    /// # Errors
    /// Ошибка запуска модуля, обработки дорожки или отмена.
    pub fn recognize(self, profile: &Profile) -> Result<Transcript, Code> {
        profile.run(
            &self.manifest,
            self.bundle,
            self.revision,
            self.cancel,
            self.progress,
            Some(self.control),
        )
    }
}

struct Author<'a> {
    client: Client<'a>,
    dir: &'a Path,
    journal: Journal,
    device: String,
    control: &'a Control,
}

impl Author<'_> {
    fn choose<'a>(&self, items: &'a [Candidate]) -> Result<Option<(&'a Candidate, Item)>, Error> {
        let path = format!("/api/v1/jobs?device_id={}", self.device);
        let queue: Vec<Item> = decode(self.client.request("GET", &path)?.call())?;
        for item in queue {
            if item.meeting_id.is_empty() && item.recording_id.is_empty() {
                continue;
            }
            if !valid_segment(&item.job_id)
                || !valid_segment(&item.meeting_id)
                || !valid_segment(&item.server_id)
                || item.revision == 0
                || item.fence < 0
                || item.fence == i64::MAX
            {
                return Err(Error::Api(ApiError::BadResponse));
            }
            if let Some(entry) = items.iter().find(|e| {
                e.meeting == item.meeting_id
                    && e.id() == item.recording_id
                    && e.server() == item.server_id
                    && e.marker.as_ref().is_some_and(|m| {
                        m.job_id.as_ref() == Some(&item.job_id)
                            && m.revision == item.revision
                            && m.input.input_hash == item.input_hash
                            && i64::try_from(m.input.bytes) == Ok(item.bytes)
                    })
            }) {
                return Ok(Some((entry, item)));
            }
        }
        Ok(None)
    }

    fn confirm(&self, entry: &Candidate) -> Result<InputPermit, Error> {
        let path = format!("/api/v1/meetings/{}/input", entry.meeting);
        let permit: Option<InputPermit> = decode(self.client.request("GET", &path)?.call())?;
        permit
            .filter(|p| {
                p.meeting_id == entry.meeting
                    && p.recording_id == entry.id()
                    && p.device_id == self.device
                    && p.accounts.iter().any(|id| id == self.client.account)
            })
            .ok_or(Error::Conflict)
    }

    fn claim(&self, item: &Item) -> Result<Assignment, Error> {
        let presence = Presence {
            scope: None,
            server_id: item.server_id.clone(),
            device_id: self.device.clone(),
            mode: Mode::Manual,
            available: true,
            input_version: 1,
            self_test_passed: false,
            source_recording_ids: vec![item.recording_id.clone()],
            direct: false,
        };
        let Reply::Presence { .. } = self.client.change(self.dir, Command::Presence(presence))? else {
            return Err(Error::Api(ApiError::BadResponse));
        };
        self.assign(item, false, Mode::Manual)
    }

    fn assign(&self, item: &Item, remote: bool, mode: Mode) -> Result<Assignment, Error> {
        if !valid_segment(&item.job_id) || item.fence < 0 || item.fence == i64::MAX || item.revision == 0 {
            return Err(Error::Api(ApiError::BadResponse));
        }
        let secondary_sources = if remote {
            let caps: super::Capabilities = decode(self.client.request("GET", "/api/v1/capabilities")?.call())?;
            caps.features.original_transfer
        } else {
            false
        };
        let claim = Claim {
            secondary_sources,
            job_id: item.job_id.clone(),
            device_id: self.device.clone(),
            mode,
            expected_fence: item.fence,
            expected_revision: item.revision,
            input_hash: item.input_hash.clone(),
        };
        let Reply::Assignment(job) = self.client.change(self.dir, Command::Claim(claim))? else {
            return Err(Error::Api(ApiError::BadResponse));
        };
        if job.job_id != item.job_id
            || job.fence != item.fence + 1
            || job.input_hash != item.input_hash
            || job.device_id != self.device
            || job.server_id != item.server_id
            || !valid_segment(&job.meeting_id)
            || !valid_segment(&job.recording_id)
            || (!remote && (job.meeting_id != item.meeting_id || job.recording_id != item.recording_id))
            || job.revision != item.revision
            || job.state != "assigned"
            || job.bytes != item.bytes
            || job.source_device_ids.len() != 1
            || job
                .author_id
                .as_ref()
                .is_some_and(|id| !secondary_sources || !job.speakers.contains_key(id))
            || job.source_device_ids.contains(&self.device) == remote
        {
            return Err(Error::Api(ApiError::BadResponse));
        }
        Ok(job)
    }

    fn release(&self, job: &Assignment, reason: Reason) {
        // При выходе из учётной записи запрещены даже новые подписи возврата.
        if self.control.closed.load(Ordering::Acquire) {
            return;
        }
        let client = Client {
            agent: self.client.agent.clone(),
            canceled: &self.control.closed,
            ..self.client
        };
        let cmd = Release {
            job_id: job.job_id.clone(),
            revision: job.revision,
            input_hash: job.input_hash.clone(),
            fence: job.fence,
            reason,
            retryable: reason != Reason::InvalidInput,
        };
        let _: Result<Reply, _> = client.change(self.dir, Command::Release(cmd));
    }

    fn process(&self, run: impl FnOnce(Work<'_>) -> Result<Transcript, Code> + Send) -> Result<Step, Error> {
        let entries = self.journal.inputs(self.client.account).map_err(|_| Error::Local)?;
        if self.control.tested {
            // После сбоя модели служба исключает устройство из очереди целиком.
            // Успешная проба возвращает доступ до запроса списка заданий.
            for server in entries
                .iter()
                .map(Candidate::server)
                .filter(|s| valid_segment(s))
                .collect::<HashSet<_>>()
            {
                let presence = Presence {
                    scope: None,
                    server_id: server.into(),
                    device_id: self.device.clone(),
                    mode: Mode::Manual,
                    available: true,
                    input_version: 1,
                    self_test_passed: true,
                    source_recording_ids: Vec::new(),
                    direct: false,
                };
                match self.client.change::<Reply>(self.dir, Command::Presence(presence)) {
                    Ok(_) => break,
                    Err(Error::Api(ApiError::Rejected)) => (),
                    Err(error) => return Err(error),
                }
            }
        }
        for entry in &entries {
            if let Some(body) = self.journal.pending_result(entry).map_err(|_| Error::Local)? {
                self.control.set(Step::Publishing);
                self.commit(entry, &body)?;
                return Ok(Step::Done);
            }
        }
        let Some((entry, item)) = self.choose(&entries)? else {
            return Ok(Step::Empty);
        };
        let permit = self.confirm(entry)?;
        let job = self.claim(&item)?;
        self.complete(entry, &job, &permit, run)
    }

    fn complete(
        &self,
        entry: &Candidate,
        job: &Assignment,
        permit: &InputPermit,
        run: impl FnOnce(Work<'_>) -> Result<Transcript, Code> + Send,
    ) -> Result<Step, Error> {
        let text = match self.run(entry, job, permit, run) {
            Ok(text) => text,
            Err((error, reason)) => {
                self.release(job, reason);
                return Err(error);
            }
        };
        self.control.set(Step::Publishing);
        if let Err(error) = self.publish(entry, job, &text) {
            if !matches!(error, Error::Api(ApiError::Unavailable | ApiError::Unauthorized)) {
                self.release(job, Reason::Returned);
            }
            return Err(error);
        }
        Ok(Step::Done)
    }
}

/// Запускает одну задачу или повторяет доставку зашифрованного результата.
/// Выполняется в блокирующем потоке. После выхода из профиля Control закрывается.
///
/// # Errors
/// Назначение или профиль недоступны, работа прервана или отклонена.
pub fn process_next(
    root: &Path,
    base: &str,
    token: &str,
    account: &str,
    control: &Control,
    run: impl FnOnce(Work<'_>) -> Result<Transcript, Code> + Send,
) -> Result<Step, Error> {
    connect(root, &root.join("meeting-keys"), base, token, account, control)?.process(run)
}

fn connect<'a>(
    root: &Path,
    dir: &'a Path,
    base: &'a str,
    token: &'a str,
    account: &'a str,
    control: &'a Control,
) -> Result<Author<'a>, Error> {
    let base = base.trim_end_matches('/');
    if !supported(base) {
        return Err(Error::Local);
    }
    let client = Client {
        agent: ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(8))
            .redirects(0)
            .build(),
        base,
        token,
        account,
        canceled: &control.cancel,
    };
    client.check()?;
    let device = keys::open(dir, base, account, false)
        .map_err(|_| Error::Local)?
        .public()
        .device_id();
    let journal = Journal::new(&root.join("meetings"), base, account);
    Ok(Author {
        client,
        dir,
        journal,
        device,
        control,
    })
}

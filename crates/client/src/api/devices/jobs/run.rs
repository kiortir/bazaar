//! Долгая работа идёт отдельно от продления. При потере срока или отказе
//! координатора останавливаем локальную работу до выхода из области потоков.

use super::{
    Assignment, Author, Bundle, Candidate, Code, Command, Duration, Error, HashSet, InputPermit, Ordering, Progress,
    Reason, Reply, Revision, Step, Transcript, Work, watch,
};
use kiotalk_core::transcript::{Backend, Engine, Language};
use kiotalk_publication::job::{Heartbeat, Stage};
use std::{sync::mpsc, time::Instant};
#[cfg(test)]
mod tests;

pub(super) const INTERVAL: Duration = Duration::from_secs(15);
pub(super) const SAFE_LIMIT: Duration = Duration::from_secs(45);

const PAUSE_LIMIT: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct Pause(Option<Instant>);

impl Pause {
    pub(super) fn tick(
        &mut self,
        now: Instant,
        last: Instant,
        stage: Stage,
        paused: bool,
    ) -> Result<Option<(Stage, Instant)>, Error> {
        if now.duration_since(last) >= SAFE_LIMIT {
            return Err(Error::Conflict);
        }
        if self.0.is_some_and(|t| now.duration_since(t) >= PAUSE_LIMIT) {
            return Err(Error::Canceled);
        }
        let changed = paused != self.0.is_some();
        if !changed && now.duration_since(last) < INTERVAL {
            return Ok(None);
        }
        let safe = now + SAFE_LIMIT;
        if paused {
            let since = *self.0.get_or_insert(now);
            Ok(Some((Stage::Paused, safe.min(since + PAUSE_LIMIT))))
        } else {
            self.0 = None;
            Ok(Some((stage, safe)))
        }
    }
}

pub(super) fn local(code: Code) -> (Error, Reason) {
    match code {
        Code::Cancelled => (Error::Canceled, Reason::Returned),
        Code::BadInput => (Error::Local, Reason::InvalidInput),
        Code::OutOfMemory => (Error::Local, Reason::Memory),
        Code::ModelInvalid | Code::UnsupportedDevice => (Error::Local, Reason::Model),
        Code::Timeout | Code::Internal => (Error::Local, Reason::Returned),
    }
}

fn local_revision(job: &Assignment, account: &str) -> Revision {
    Revision {
        server_id: job.server_id.clone(),
        meeting_id: job.meeting_id.clone(),
        revision: job.revision.into(),
        input_hash: job.input_hash.clone(),
        author_id: account.to_owned(),
        performer_id: account.to_owned(),
        engine: Engine {
            build: String::new(),
            model: String::new(),
            language: Language::Ru,
            backend: Backend::Cpu,
        },
    }
}

impl Author<'_> {
    pub(super) fn heartbeat(&self, job: &Assignment, stage: Stage, done: u32, total: u32) -> Result<(), Error> {
        let cmd = Heartbeat {
            job_id: job.job_id.clone(),
            fence: job.fence,
            input_hash: job.input_hash.clone(),
            revision: job.revision,
            stage,
            done,
            total,
        };
        match self.client.change(self.dir, Command::Heartbeat(cmd))? {
            Reply::Progress { fence, .. } if fence == job.fence => Ok(()),
            _ => Err(Error::Conflict),
        }
    }

    pub(super) fn run(
        &self,
        entry: &Candidate,
        job: &Assignment,
        permit: &InputPermit,
        run: impl FnOnce(Work<'_>) -> Result<Transcript, Code> + Send,
    ) -> Result<Transcript, (Error, Reason)> {
        let tracks = entry
            .marker
            .as_ref()
            .ok_or((Error::Local, Reason::InvalidInput))?
            .input
            .tracks;
        self.control.set(Step::Preparing);
        let mut last = Instant::now();
        let mut pause = Pause::default();
        self.heartbeat(job, Stage::Recognizing, 0, tracks)
            .map_err(|e| (e, Reason::Network))?;
        let cancel = &self.control.cancel;
        let accounts: HashSet<_> = permit.accounts.iter().cloned().collect();
        let account = self.client.account;
        let (updates, progress) = watch::channel(Progress::Starting);
        let (tx, rx) = mpsc::channel();
        let control = self.control;
        let text = std::thread::scope(|scope| {
            scope.spawn(move || {
                let execute = || {
                    let (manifest, bundle) =
                        Bundle::prepare_until(entry.folder(), &accounts, cancel).map_err(|_| {
                            if cancel.load(Ordering::Acquire) {
                                Code::Cancelled
                            } else {
                                Code::BadInput
                            }
                        })?;
                    if manifest.recording_id != job.recording_id
                        || manifest.duration_ms != permit.duration_ms
                        || !entry.matches_room(&manifest.room)
                        || bundle.input_hash().map_err(|_| Code::BadInput)? != job.input_hash
                    {
                        return Err(Code::BadInput);
                    }
                    let revision = local_revision(job, account);
                    control.set(Step::Running(Progress::Starting));
                    run(Work {
                        control,
                        manifest,
                        bundle,
                        revision,
                        cancel,
                        progress: &updates,
                    })
                };
                let _ = tx.send(execute());
            });
            let mut done = 0;
            loop {
                match rx.recv_timeout(Duration::from_millis(150)) {
                    Ok(result) => return result.map_err(local),
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Err(local(Code::Internal)),
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                }
                if cancel.load(Ordering::Acquire) {
                    return Err(local(Code::Cancelled));
                }
                let step = *progress.borrow();
                if step != Progress::Starting {
                    control.set(Step::Running(step));
                }
                if let Progress::Track { completed, .. } = step {
                    done = done.max(u32::try_from(completed).unwrap_or_default().min(tracks));
                }
                let started = Instant::now();
                let pulse = pause.tick(started, last, Stage::Recognizing, control.paused());
                match pulse {
                    Ok(Some((stage, _))) => {
                        if let Err(e) = self.heartbeat(job, stage, done, tracks) {
                            control.cancel();
                            return Err((e, Reason::Network));
                        }
                        last = started;
                    }
                    Ok(None) => (),
                    Err(e) => {
                        control.cancel();
                        return Err((e, Reason::Returned));
                    }
                }
            }
        })?;
        if last.elapsed() >= SAFE_LIMIT || cancel.load(Ordering::Acquire) {
            return Err(local(Code::Cancelled));
        }
        self.heartbeat(job, Stage::Recognizing, tracks, tracks)
            .map_err(|e| (e, Reason::Network))?;
        Ok(text)
    }
}

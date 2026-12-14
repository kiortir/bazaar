//! Передача и распознавание идут в фоновом потоке. Основной цикл
//! продлевает только текущую попытку и освобождает её при отказе.
use super::Progress;
use super::{
    Code, Download, Duration, Error, Handle, Ordering, PeerConnectionFactory, Reason, Received, SocketAddr, Stage,
    Step, Task, Transcript, Work, payload, run,
};
use std::{sync::mpsc, time::Instant};
use tokio::sync::watch;

type Outcome<T> = Result<T, (Error, Reason)>;

fn failed(e: payload::Error) -> (Error, Reason) {
    match e {
        payload::Error::Cancelled => (Error::Canceled, Reason::Returned),
        payload::Error::Interrupted => (Error::Local, Reason::NoDirect),
        payload::Error::Denied => (Error::Conflict, Reason::Returned),
        payload::Error::Corrupt | payload::Error::Inventory | payload::Error::Frame => {
            (Error::Local, Reason::InvalidInput)
        }
        _ => (Error::Local, Reason::Returned),
    }
}

impl Task<'_> {
    async fn receive(
        &self,
        factory: &PeerConnectionFactory,
        stun: Option<SocketAddr>,
    ) -> Result<Received, payload::Error> {
        let mut download = Download::tracking(self.peer.control.received.clone());
        let cancel = &self.peer.control.cancel;
        for attempt in 0..2 {
            if cancel.load(Ordering::Acquire) {
                return Err(payload::Error::Cancelled);
            }
            let mut link = self.peer.open(&self.pair, factory, stun).await?;
            let outcome = download.receive(&mut link, cancel).await;
            if matches!(outcome, Err(payload::Error::Space)) {
                self.peer.control.set(Step::Space);
            }
            link.close().await;
            match outcome {
                Err(payload::Error::Interrupted) if attempt == 0 => {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
                result => return result,
            }
        }
        Err(payload::Error::Interrupted)
    }

    fn monitor<T: Send>(
        &self,
        stage: Stage,
        total: u32,
        audio: Option<&Received>,
        work: impl FnOnce(&watch::Sender<Progress>) -> Outcome<T> + Send,
    ) -> Outcome<T> {
        let pulse = |phase, done, limit: Option<Instant>| {
            let start = Instant::now();
            self.api
                .heartbeat(&self.job, phase, done, total)
                .map_err(|e| (e, Reason::Network))?;
            if let Some(data) = audio {
                data.renew(limit.unwrap_or(start + run::SAFE_LIMIT)).map_err(failed)?;
            }
            Ok(start)
        };
        let mut last = pulse(stage, 0, None)?;
        let mut pause = run::Pause::default();
        let control = self.peer.control;
        let (tx, rx) = mpsc::sync_channel(1);
        let (updates, progress) = watch::channel(Progress::Starting);
        let mut done = 0;
        let value = std::thread::scope(|scope| {
            scope.spawn(move || {
                let _ = tx.send(work(&updates));
            });
            loop {
                if control.cancel.load(Ordering::Acquire) {
                    if let Some(data) = audio {
                        data.erase();
                    }
                    return Err(run::local(Code::Cancelled));
                }
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(value) => return value,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Err(run::local(Code::Internal)),
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                }
                if stage == Stage::Recognizing {
                    let step = *progress.borrow();
                    control.set(Step::Running(step));
                    if let Progress::Track { completed, .. } = step {
                        done = done.max(u32::try_from(completed).unwrap_or_default().min(total));
                    }
                }
                if stage == Stage::Transferring && control.paused() {
                    control.cancel();
                }
                let request = pause.tick(Instant::now(), last, stage, control.paused());
                if !matches!(request, Ok(None)) {
                    let next = match request {
                        Ok(Some((phase, until))) => pulse(phase, done, Some(until)),
                        Err(e) => Err((e, Reason::Returned)),
                        Ok(None) => continue,
                    };
                    match next {
                        Ok(start) => last = start,
                        Err(e) => {
                            control.cancel();
                            if let Some(data) = audio {
                                data.erase();
                            }
                            return Err(e);
                        }
                    }
                }
            }
        })?;
        if last.elapsed() >= run::SAFE_LIMIT || control.cancel.load(Ordering::Acquire) {
            return Err(run::local(Code::Cancelled));
        }
        pulse(stage, total, None)?;
        Ok(value)
    }

    fn execute(
        &self,
        runtime: &Handle,
        stun: Option<SocketAddr>,
        run: impl FnOnce(Work<'_>) -> Result<Transcript, Code> + Send,
    ) -> Outcome<()> {
        self.peer.control.set(Step::Receiving {
            saved: 0,
            total: u64::try_from(self.job.bytes).unwrap_or_default(),
        });
        let audio = self.monitor(Stage::Transferring, 1, None, |_| {
            let factory = PeerConnectionFactory::default();
            runtime.block_on(self.receive(&factory, stun)).map_err(failed)
        })?;
        let binding = audio.binding().map_err(failed)?;
        if binding.server_id != self.job.server_id
            || binding.recording_id != self.job.recording_id
            || i64::try_from(binding.bytes) != Ok(self.job.bytes)
            || binding.target.account_id != self.peer.account
            || !self.job.speakers.contains_key(&binding.source.account_id)
            || !audio
                .inventory()
                .map_err(failed)?
                .tracks
                .iter()
                .all(|t| self.job.speakers.contains_key(&t.account_id))
        {
            return Err((Error::Conflict, Reason::InvalidInput));
        }
        let text = self.monitor(Stage::Recognizing, binding.tracks, Some(&audio), |progress| {
            run(Work {
                control: self.peer.control,
                progress,
                audio: &audio,
                job: &self.job,
                cancel: &self.peer.control.cancel,
            })
            .map_err(run::local)
        })?;
        drop(audio);
        self.peer.control.set(Step::Publishing);
        self.publish(&text).map_err(|e| (e, Reason::Returned))
    }

    /// Блокирующий вызов из фонового потока. Прямой путь обязателен.
    /// # Errors
    /// Потеря назначения или соединения, отмена, ошибка обработки или публикации.
    pub fn process(
        self,
        runtime: &Handle,
        stun: Option<SocketAddr>,
        run: impl FnOnce(Work<'_>) -> Result<Transcript, Code> + Send,
    ) -> Result<Step, Error> {
        match self.execute(runtime, stun, run) {
            Ok(()) => Ok(Step::Done),
            Err((error, reason)) => {
                self.api.release(&self.job, reason);
                if self.peer.control.step() == Step::Space {
                    return Ok(Step::Space);
                }
                if reason == Reason::NoDirect {
                    return Ok(Step::NoDirect);
                }
                Err(error)
            }
        }
    }
}

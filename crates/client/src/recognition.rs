//! Один локальный исполнитель. Владелец задачи отменяет её при входе в звонок
//! или смене профиля. Выбор пакета и устройства приходит только от локального клиента.

pub mod catalog;
pub mod queue;

use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::api::devices::jobs::Control;
use kiotalk_asr::{
    bundle::Bundle,
    process::{Error, Worker},
    protocol::{Backend, Code, Language, Model},
};
use kiotalk_core::{
    recording::manifest::Manifest,
    transcript::{self, Revision, Transcript, assemble, worker::TrackResult},
};
use tokio::{runtime::Handle, sync::watch, task::JoinHandle};

/// Создаётся только из проверенного каталога. Файлы проверяются в фоновом потоке.
pub struct Profile {
    // Уже выданная задача держит версию даже до запуска фонового потока.
    lease: Option<std::fs::File>,
    executable: PathBuf,
    device: u16,
    model: Model,
    backend: Backend,
    language: Language,
    package: catalog::Package,
    weights: catalog::Package,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Starting,
    Restarting,
    Track {
        completed: usize,
        total: usize,
        processed_ms: u64,
    },
    Assembling,
}

pub struct LocalTask {
    cancel: Arc<AtomicBool>,
    progress: watch::Receiver<Progress>,
    result: JoinHandle<Result<Transcript, Code>>,
}

impl LocalTask {
    /// Забирает дескрипторы подготовленных файлов до завершения фонового потока.
    #[must_use]
    pub fn start(runtime: &Handle, profile: Profile, manifest: Manifest, bundle: Bundle, revision: Revision) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let (updates, progress) = watch::channel(Progress::Starting);
        let result = runtime.spawn_blocking(move || profile.run(&manifest, bundle, revision, &flag, &updates, None));
        Self {
            cancel,
            progress,
            result,
        }
    }

    /// Снимок без ожидания и без передачи реплик в события интерфейса.
    #[must_use]
    pub fn progress(&self) -> Progress {
        *self.progress.borrow()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// # Errors
    /// Только машинный код. Тексты и локальные пути в ошибку не попадают.
    pub async fn finish(mut self) -> Result<Transcript, Code> {
        (&mut self.result).await.map_err(|_| Code::Internal)?
    }
}

impl Drop for LocalTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn with_restart<T>(
    cancel: &AtomicBool,
    updates: &watch::Sender<Progress>,
    mut attempt: impl FnMut(bool) -> Result<T, Error>,
) -> Result<T, Code> {
    let mut restarted = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Code::Cancelled);
        }
        let result = attempt(restarted);
        if cancel.load(Ordering::Relaxed) {
            return Err(Code::Cancelled);
        }
        match result {
            Ok(value) => return Ok(value),
            Err(Error::Worker(Code::Timeout)) if !restarted => (),
            Err(Error::Channel(e)) if !restarted && e.kind() == io::ErrorKind::BrokenPipe => (),
            Err(Error::Worker(code)) => return Err(code),
            Err(Error::Protocol | Error::Channel(_)) => return Err(Code::Internal),
        }
        restarted = true;
        updates.send_replace(Progress::Restarting);
    }
}

impl Profile {
    /// До получения назначения проверяем, что установленная версия
    /// поддерживает чтение по каналу без незашифрованного файла.
    pub(crate) fn supports_stream(&self, cancel: &AtomicBool) -> Result<bool, Code> {
        let _locked = self.lock_package(cancel)?;
        Worker::start_limited(&self.executable, self.backend, self.model, self.device, None, cancel)
            .map(|worker| worker.supports_stream())
            .map_err(|e| match e {
                Error::Worker(code) => code,
                _ => Code::Internal,
            })
    }

    pub(crate) fn run(
        &self,
        manifest: &Manifest,
        mut bundle: Bundle,
        mut revision: Revision,
        cancel: &AtomicBool,
        updates: &watch::Sender<Progress>,
        control: Option<&Control>,
    ) -> Result<Transcript, Code> {
        manifest.validate().map_err(|_| Code::BadInput)?;
        if !bundle.matches(manifest) || bundle.input_hash().map_err(|_| Code::BadInput)? != revision.input_hash {
            return Err(Code::BadInput);
        }
        let (engine, results) =
            self.run_tracks(bundle.tracks.len(), cancel, updates, control, |i, worker, report| {
                worker.recognize(
                    &mut bundle.tracks[i],
                    self.language,
                    control.map_or(cancel, Control::stop_flag),
                    report,
                )
            })?;
        revision.engine = engine;
        assemble(manifest, revision, results).map_err(|_| Code::BadInput)
    }

    pub(crate) fn run_remote(
        &self,
        work: &crate::api::devices::jobs::remote::Work<'_>,
        updates: &watch::Sender<Progress>,
    ) -> Result<Transcript, Code> {
        use crate::transfer::payload::Error as Transfer;
        let total = work.audio.inventory().map_err(|_| Code::Cancelled)?.tracks.len();
        let (engine, results) =
            self.run_tracks(total, work.cancel, updates, Some(work.control), |i, worker, report| {
                work.audio
                    .recognize_track(i, worker, self.language, work.control.stop_flag(), report)
                    .map_err(|e| {
                        Error::Worker(match e {
                            Transfer::Recognition(code) => code,
                            Transfer::Denied | Transfer::Cancelled => Code::Cancelled,
                            Transfer::Corrupt | Transfer::Inventory => Code::BadInput,
                            _ => Code::Internal,
                        })
                    })
            })?;
        work.assemble(engine, results)
    }

    fn run_tracks(
        &self,
        total: usize,
        cancel: &AtomicBool,
        updates: &watch::Sender<Progress>,
        control: Option<&Control>,
        mut recognize: impl FnMut(usize, &mut Worker, &mut dyn FnMut(u64)) -> Result<TrackResult, Error>,
    ) -> Result<(transcript::Engine, Vec<TrackResult>), Code> {
        let _locked = self.lock_package(cancel)?;
        let mut worker = None;
        let mut results = Vec::new();
        let interrupt = control.map_or(cancel, Control::stop_flag);
        while results.len() < total {
            let completed = results.len();
            if let Some(c) = control {
                c.checkpoint()?;
            }
            let reply = with_restart(interrupt, updates, |restart| {
                if restart {
                    worker.take();
                }
                if worker.is_none() {
                    worker = Some(Worker::start_limited(
                        &self.executable,
                        self.backend,
                        self.model,
                        self.device,
                        None,
                        interrupt,
                    )?);
                }
                let engine = worker.as_mut().ok_or(Error::Protocol)?;
                recognize(completed, engine, &mut |processed_ms| {
                    updates.send_replace(Progress::Track {
                        completed,
                        total,
                        processed_ms,
                    });
                })
            });
            if matches!(reply, Err(Code::Cancelled))
                && interrupt.load(Ordering::Acquire)
                && !cancel.load(Ordering::Acquire)
            {
                worker.take();
                continue;
            }
            results.push(reply?);
        }
        if let Some(c) = control {
            c.checkpoint()?;
        }
        updates.send_replace(Progress::Assembling);
        let build = worker.as_ref().ok_or(Code::BadInput)?.hello().build.clone();
        let backend = match self.backend {
            Backend::Cpu => transcript::Backend::Cpu,
            Backend::Vulkan => transcript::Backend::Vulkan,
            Backend::Cuda => transcript::Backend::Cuda,
        };
        let model = self.model.name().into();
        let language = match self.language {
            Language::Ru => transcript::Language::Ru,
            Language::Auto => transcript::Language::Auto,
        };
        if cancel.load(Ordering::Relaxed) {
            return Err(Code::Cancelled);
        }
        Ok((
            transcript::Engine {
                build,
                backend,
                model,
                language,
            },
            results,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_a_timeout_only_once_and_never_retries_invalid_data() {
        let flag = AtomicBool::new(false);
        let (tx, _) = watch::channel(Progress::Starting);
        let mut calls = 0;
        let result = with_restart::<()>(&flag, &tx, |restart| {
            calls += 1;
            assert_eq!(restart, calls > 1);
            Err(Error::Worker(Code::Timeout))
        });
        assert_eq!(result, Err(Code::Timeout));
        assert_eq!(calls, 2);
        let result = with_restart::<()>(&flag, &tx, |restart| {
            assert!(!restart);
            Err(Error::Protocol)
        });
        assert_eq!(result, Err(Code::Internal));
    }

    #[test]
    fn a_crash_retries_only_the_current_track_and_cancellation_discards_late_text() {
        let flag = AtomicBool::new(false);
        let (tx, _) = watch::channel(Progress::Starting);
        let result = with_restart(&flag, &tx, |retry| {
            if retry {
                Ok(42)
            } else {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        });
        assert_eq!(result, Ok(42));
        let result = with_restart(&flag, &tx, |_| {
            flag.store(true, Ordering::Relaxed);
            Ok(42)
        });
        assert_eq!(result, Err(Code::Cancelled));
    }
}

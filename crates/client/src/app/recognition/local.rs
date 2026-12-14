//! Локальный путь не принимает токен, адрес координатора или журнал встреч.
use super::{App, Arc, Ordering, Profile, Receiver, Setup, TryRecvError, mpsc};
use crate::{
    recognition::Progress,
    ui::screens::recognition::local::{APPROXIMATE, Action, State},
};
use kiotalk_asr::{bundle::Bundle, protocol::Code};
use kiotalk_core::{
    recording::local::{Import, Kind},
    transcript::{
        Backend, Engine, Language, Revision,
        export::{Format, render},
    },
};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};
use tokio::sync::watch;

pub(super) struct Task {
    cancel: Arc<AtomicBool>,
    progress: watch::Receiver<Progress>,
    reply: Receiver<State>,
}

impl Task {
    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Setup {
    pub(super) fn poll_local(&mut self) {
        let Some(task) = &self.local else { return };
        let state = match task.reply.try_recv() {
            Err(TryRecvError::Empty) => {
                if let Some(State::Recognizing(p)) = &mut self.panel.local {
                    *p = *task.progress.borrow();
                }
                return;
            }
            Err(TryRecvError::Disconnected) => State::Failed("Не удалось завершить операцию."),
            Ok(state) => state,
        };
        self.panel.local = Some(state);
        self.local = None;
    }
}

enum Work {
    Check(PathBuf),
    Restore(Box<Import>, PathBuf),
    Recognize(Box<Import>),
}

fn restore(recording: &Import, parent: &Path, cancel: &AtomicBool) -> io::Result<(Import, PathBuf)> {
    let dir = tempfile::Builder::new().prefix("Восстановлено-").tempdir_in(parent)?;
    recording.restore(dir.path(), cancel)?;
    let copy = Import::open(dir.path())?;
    Ok((copy, dir.keep()))
}

fn recognize(recording: Import, cancel: &AtomicBool, progress: &watch::Sender<Progress>) -> Result<String, Code> {
    let profile = Profile::installed()?;
    let legacy = recording.kind() == Kind::Legacy;
    let (manifest, bundle) = Bundle::prepare_local(recording, cancel).map_err(|_| Code::BadInput)?;
    let revision = Revision {
        server_id: "local".into(),
        meeting_id: manifest.recording_id.clone(),
        revision: 1,
        input_hash: bundle.input_hash().map_err(|_| Code::BadInput)?,
        author_id: "local".into(),
        performer_id: "local".into(),
        engine: Engine {
            build: String::new(),
            model: String::new(),
            backend: Backend::Cpu,
            language: Language::Ru,
        },
    };
    let result = profile.run(&manifest, bundle, revision, cancel, progress, None)?;
    let text = render(&result, Format::Text).map_err(|_| Code::Internal)?;
    Ok(if legacy {
        format!("{APPROXIMATE}\n\n{text}")
    } else {
        text
    })
}

impl Work {
    fn execute(self, cancel: &AtomicBool, progress: &watch::Sender<Progress>) -> State {
        let state = match self {
            Self::Check(folder) => match Import::open(&folder) {
                Ok(recording) => State::Preview {
                    recording: Box::new(recording),
                    restored: None,
                },
                Err(_) => State::Failed(
                    "Не удалось открыть запись. Проверьте manifest.json, формат и наличие всех дорожек WAV.",
                ),
            },
            Self::Restore(recording, parent) => match restore(&recording, &parent, cancel) {
                Ok((copy, path)) => State::Preview {
                    recording: Box::new(copy),
                    restored: Some(path),
                },
                Err(_) => State::Failed("Не удалось восстановить запись. Проверьте файлы и свободное место."),
            },
            Self::Recognize(recording) => match recognize(*recording, cancel, progress) {
                Ok(text) => State::Ready { text, message: None },
                Err(Code::BadInput) => State::Failed("Не удалось проверить или обработать звук этой записи."),
                Err(_) => State::Failed("Проверьте установку модуля распознавания и выбранное устройство."),
            },
        };
        if cancel.load(Ordering::Acquire) && !matches!(state, State::Preview { restored: Some(_), .. }) {
            return State::Failed("Операция отменена.");
        }
        state
    }
}

fn save(text: &str, path: &Path) -> io::Result<()> {
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

impl App {
    pub(super) fn local_recording(&mut self, action: Action) {
        let Some(setup) = self.recognition.as_mut() else { return };
        if setup.busy() || self.commands.is_some() {
            return;
        }
        let panel = &mut setup.panel.local;
        let work = match action {
            Action::Back => {
                *panel = None;
                return;
            }
            Action::Pick => {
                let Some(folder) = rfd::FileDialog::new().set_title("Папка записи kiotalk").pick_folder()
                else {
                    return;
                };
                *panel = Some(State::Checking);
                Work::Check(folder)
            }
            Action::Restore => {
                let Some(parent) = rfd::FileDialog::new()
                    .set_title("Где создать папку восстановленной записи")
                    .pick_folder()
                else {
                    return;
                };
                let Some(State::Preview { recording, .. }) = panel.take() else {
                    return;
                };
                *panel = Some(State::Restoring);
                Work::Restore(recording, parent)
            }
            Action::Recognize => {
                if self.devices.queue.busy() {
                    *panel = Some(State::Failed("Дождитесь завершения текущей работы в очереди."));
                    return;
                }
                let Some(State::Preview { recording, .. }) = panel.take() else {
                    return;
                };
                *panel = Some(State::Recognizing(Progress::Starting));
                Work::Recognize(recording)
            }
            Action::Save => {
                let Some(State::Ready { text, message }) = panel else {
                    return;
                };
                let Some(path) = rfd::FileDialog::new()
                    .set_file_name("Расшифровка.txt")
                    .add_filter("TXT", &["txt"])
                    .save_file()
                else {
                    return;
                };
                *message = Some(
                    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")) && save(text, &path).is_ok() {
                        "Файл сохранён."
                    } else {
                        "Не удалось сохранить TXT."
                    },
                );
                return;
            }
        };
        let (updates, progress) = watch::channel(Progress::Starting);
        let (tx, reply) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::default());
        setup.local = Some(Task {
            cancel: cancel.clone(),
            reply,
            progress,
        });
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            if tx.send(work.execute(&cancel, &updates)).is_ok() {
                ctx.request_repaint();
            }
        });
    }
}

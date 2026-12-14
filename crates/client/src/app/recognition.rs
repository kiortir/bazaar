//! Один запрос к установщику. Закрытие окна или смена пользователя отменяют
//! незавершённую операцию. Сетевого запроса при открытии настроек нет.
mod local;
use std::sync::{
    Arc,
    atomic::Ordering,
    mpsc::{self, Receiver, TryRecvError},
};

use super::App;
use crate::{
    api::{
        ApiError,
        devices::{
            Error,
            jobs::{self, Control, Step, read, remote::Peer},
        },
    },
    recognition::Profile,
    recognition::catalog::install::{self, Action, Failure, Inventory, Monitor},
    ui::screens::recognition::{Command, Direct, History, Job, Panel, Source},
};

type Reply = Result<Inventory, Failure>;

#[derive(Default)]
pub(super) struct Setup {
    local: Option<local::Task>,
    sources: Option<Receiver<std::io::Result<Vec<Source>>>>,
    reading: Option<(Arc<Control>, Receiver<History>)>,
    tested: bool,
    task: Option<(Arc<Control>, Receiver<Step>)>,
    panel: Panel,
    pending: Option<(Arc<Monitor>, Receiver<Reply>)>,
}

impl Setup {
    pub(super) fn busy(&self) -> bool {
        self.task.is_some() || self.pending.is_some() || self.local.is_some()
    }
    fn cancel(&self) {
        if let Some(local) = &self.local {
            local.cancel();
        }
        if let Some((control, _)) = &self.task {
            control.cancel();
        }
        if let Some((monitor, _)) = &self.pending {
            monitor.cancel.store(true, Ordering::Release);
        }
    }

    fn poll(&mut self) {
        self.poll_local();
        if let Some(rx) = &self.sources {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => (),
                response => {
                    if let Some(direct) = self.panel.direct.as_mut() {
                        match response {
                            Ok(Ok(items)) => direct.sources = Some(items),
                            _ => direct.failed = true,
                        }
                    }
                    self.sources = None;
                }
            }
        }
        if let Some((_, rx)) = &self.reading {
            self.panel.history = match rx.try_recv() {
                Ok(view) => view,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => History::Failed,
            };
            self.reading = None;
        }
        if let Some((control, rx)) = &self.task {
            self.panel.work = Some(match rx.try_recv() {
                Ok(step) => step,
                Err(TryRecvError::Empty) => {
                    self.panel.work = Some(control.step());
                    return;
                }
                Err(TryRecvError::Disconnected) => Step::Failed,
            });
            self.task = None;
        }
        let Some((_, rx)) = &self.pending else { return };
        let result = match rx.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Failure::Storage),
        };
        self.pending = None;
        self.tested &= result.is_ok();
        self.panel.receive(result);
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        if let Some((control, _)) = &self.reading {
            control.close();
        }
        if let Some((control, _)) = &self.task {
            control.close();
        }
        self.cancel();
    }
}

impl App {
    fn browse(&mut self, item: Option<kiotalk_publication::Recent>) {
        if !self.devices.can_read() || self.forced_sign_out || self.commands.is_some() {
            return;
        }
        let Some(setup) = self.recognition.as_mut() else {
            return;
        };
        if setup.reading.is_some() || setup.pending.is_some() || setup.task.is_some() {
            return;
        }
        let Some(account) = &self.account else {
            return;
        };
        let Some(root) = dirs::data_local_dir().map(|dir| dir.join(kiotalk_core::APP_NAME)) else {
            return;
        };
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let account = account.id.clone();
        let control = Arc::new(Control::default());
        let (tx, rx) = mpsc::channel();
        setup.reading = Some((control.clone(), rx));
        setup.panel.history = History::Loading;
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            let view = if let Some(item) = item {
                read::open(&root, &base, &token, &account, &control, &item).map(|text| History::Text(Box::new(text)))
            } else {
                read::recent(&root, &base, &token, &account, &control).map(History::List)
            };
            if tx.send(view.unwrap_or(History::Failed)).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    fn open_direct(&mut self) {
        if !self.devices.can_transfer() || self.forced_sign_out || self.commands.is_some() {
            return;
        }
        let Some(setup) = self.recognition.as_mut() else { return };
        let Some(account) = self.account.as_ref().map(|a| a.id.clone()) else {
            return;
        };
        let Some(root) = dirs::data_local_dir().map(|d| d.join(kiotalk_core::APP_NAME)) else {
            return;
        };
        let base = self.settings.service_url.clone();
        let (tx, rx) = mpsc::channel();
        setup.sources = Some(rx);
        setup.panel.direct = Some(Direct::default());
        setup.panel.work = None;
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            let journal =
                crate::meetings::journal::Journal::new(&root.join("meetings"), base.trim_end_matches('/'), &account);
            let items = journal.inputs(&account).map(|entries| {
                entries
                    .into_iter()
                    .filter_map(|entry| {
                        entry.marker.as_ref()?.job_id.as_ref()?;
                        Some(Source {
                            server: entry.server().into(),
                            recording: entry.id().into(),
                            label: entry.folder().file_name()?.to_string_lossy().into_owned(),
                        })
                    })
                    .collect()
            });
            if tx.send(items).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    fn process_recording(&mut self, job: Job) {
        if !self.devices.can_process() || self.commands.is_some() || self.forced_sign_out {
            return;
        }
        if let Job::Take { server } | Job::Offer { server, .. } = &job
            && (!self.devices.can_transfer() || !self.known_servers.iter().any(|s| s.id == *server))
        {
            return;
        }
        let Some(account) = &self.account else {
            return;
        };
        let Some(setup) = self.recognition.as_mut() else {
            return;
        };
        if setup.task.is_some() || setup.pending.is_some() {
            return;
        }
        let Some(dir) = dirs::data_local_dir() else {
            setup.panel.work = Some(Step::Failed);
            return;
        };
        let root = dir.join(kiotalk_core::APP_NAME);
        let account = account.id.clone();
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tested = std::mem::take(&mut self.devices.queue.tested) | std::mem::take(&mut setup.tested);
        let control = Arc::new(Control::new(tested));
        let (tx, rx) = mpsc::channel();
        setup.panel.work = Some(Step::Searching);
        setup.task = Some((control.clone(), rx));
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            let run = || {
                let peer = Peer::new(&root, &base, &token, &account, &control);
                let runtime = tokio::runtime::Handle::current();
                if let Job::Offer { server, recording } = &job {
                    return peer.share(server, recording, &runtime);
                }
                let Ok(profile) = Profile::installed() else {
                    return Ok(Step::MissingModule);
                };
                if let Job::Take { server } = &job {
                    match profile.supports_stream(control.cancelled()) {
                        Ok(true) => (),
                        Ok(false) => return Ok(Step::UpdateModule),
                        Err(kiotalk_asr::protocol::Code::Cancelled) => return Err(Error::Canceled),
                        Err(_) => return Ok(Step::MissingModule),
                    }
                    let Some(task) = peer.take(server)? else {
                        return Ok(Step::Empty);
                    };
                    return task.process(&runtime, None, |work| work.recognize(&profile));
                }
                jobs::process_next(&root, &base, &token, &account, &control, |work| {
                    work.recognize(&profile)
                })
            };
            let step = match run() {
                Ok(status) => status,
                Err(Error::Canceled) => Step::Cancelled,
                Err(Error::Api(ApiError::Unavailable)) => Step::Unavailable,
                Err(_) => Step::Failed,
            };
            if tx.send(step).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub(super) fn open_recognition(&mut self) {
        if self.commands.is_some() || self.profile.is_none() {
            return;
        }
        self.recognition = Some(Setup::default());
        self.request_recognition(Action::Inspect);
    }

    fn request_recognition(&mut self, action: Action) {
        let Some(setup) = self.recognition.as_mut() else { return };
        if setup.pending.is_some() || setup.task.is_some() {
            return;
        }
        let monitor = Arc::new(Monitor::default());
        setup.tested = matches!(action, Action::Test | Action::Install(..) | Action::Rollback);
        let (tx, rx) = mpsc::channel();
        setup.pending = Some((monitor.clone(), rx));
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            let reply = install::execute(action, &monitor);
            if tx.send(reply).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub(super) fn show_recognition(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(profile) = self.profile.as_mut() else {
            self.recognition = None;
            return false;
        };
        profile.recognition_available = self.commands.is_none();
        if !profile.recognition_available {
            self.recognition = None;
        }
        let Some(setup) = self.recognition.as_mut() else {
            return false;
        };
        setup.poll();
        if self.devices.can_queue() && setup.pending.is_none() && std::mem::take(&mut setup.tested) {
            self.devices.queue.tested = true;
        }
        if !self.devices.can_read() || self.forced_sign_out {
            if let Some((control, _)) = setup.reading.take() {
                control.close();
            }
            setup.panel.history = History::Off;
        } else if matches!(setup.panel.history, History::Off) {
            setup.panel.history = History::Idle;
        }
        let queue = self.devices.can_queue() && !self.forced_sign_out;
        setup.panel.enabled = self.devices.can_process() && !self.forced_sign_out && !self.devices.queue.busy();
        if setup.panel.enabled && self.devices.can_transfer() {
            setup.panel.servers.clone_from(&self.known_servers);
        } else {
            setup.panel.servers.clear();
            if setup.panel.direct.take().is_some() {
                setup.cancel();
            }
        }
        if !setup.panel.enabled
            && let Some((control, _)) = &setup.task
        {
            control.close();
        }
        match setup
            .panel
            .show(ui, setup.pending.as_ref().map(|(monitor, _)| monitor.as_ref()), queue)
        {
            Some(Command::Close) => self.recognition = None,
            Some(Command::Local(action)) => self.local_recording(action),
            Some(Command::Cancel) => setup.cancel(),
            Some(Command::Process(job)) => self.process_recording(job),
            Some(Command::Queue) => self.open_queue(true),
            Some(Command::Direct) => self.open_direct(),
            Some(Command::Browse(None)) if self.devices.can_sync() => self.open_meetings(),
            Some(Command::Browse(item)) => self.browse(item),
            Some(Command::Request(action)) => self.request_recognition(action),
            None => {}
        }
        true
    }
}

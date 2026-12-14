//! На устройство приходится один фоновый запрос. Права проверяем и перед
//! запуском, и во время работы. Другие серверы опрашиваем по очереди.
mod request;
#[cfg(test)]
mod tests;

use crate::{
    api::{
        ApiError, ServerBrief,
        devices::{
            Error,
            jobs::{Control, Step, queue::Outcome, remote::Peer},
        },
    },
    app::App,
    recognition::queue::{Access, Monitor},
    ui::screens::queue::{Action, Panel, Tab},
};
use kiotalk_core::settings::QueueSettings;
use kiotalk_publication::job::Scope;
use request::{Answer, Request};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

struct Flight {
    control: Arc<Control>,
    request: Request,
    rx: Receiver<Result<Answer, Error>>,
}

#[derive(Default)]
pub(in crate::app) struct Pump {
    pub(in crate::app) tested: bool,
    panel: Panel,
    open: bool,
    refresh: bool,
    monitor: Monitor,
    flight: Option<Flight>,
    announced: BTreeMap<String, (Scope, Instant)>,
}

impl Drop for Pump {
    fn drop(&mut self) {
        if let Some(f) = &self.flight {
            f.control.close();
        }
    }
}

impl super::State {
    fn queue_access(&self) -> Access {
        if !self.can_transfer() {
            Access::Local
        } else if self.view.as_ref().is_some_and(|v| v.workers) {
            Access::Team
        } else {
            Access::Participants
        }
    }
}

fn scope(prefs: &QueueSettings, id: &str, access: Access) -> Option<Scope> {
    let modes = prefs.teams.get(id)?;
    let s = Scope {
        own: modes.own,
        participant: access.direct() && modes.participant,
        helper: access == Access::Team && modes.helper,
    };
    (s.own || s.participant || s.helper).then_some(s)
}

impl Pump {
    pub(in crate::app) fn busy(&self) -> bool {
        self.flight.as_ref().is_some_and(|f| f.request.processing())
    }

    fn active(&self, prefs: &QueueSettings) -> bool {
        self.open
            || self.refresh
            || self.flight.is_some()
            || !self.announced.is_empty()
            || !prefs.teams.is_empty()
            || !self.panel.batch.pending.is_empty()
    }

    fn receive(&mut self, prefs: &QueueSettings, servers: &[ServerBrief], access: Access) -> Result<(), ApiError> {
        let Some(f) = &self.flight else { return Ok(()) };
        if f.request.processing() {
            if self.panel.current.is_none() {
                self.panel.current = f.control.current().cloned();
            }
            if !f
                .request
                .still_allowed(prefs, servers, access, self.panel.current.as_ref())
            {
                self.panel.current = None;
                f.control.cancel();
            }
            f.control.pause(self.panel.hold.is_some());
            self.panel.active = Some(f.control.step());
        }
        let reply = match f.rx.try_recv() {
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err(Error::Local),
            Ok(r) => r,
        };
        self.panel.active = None;
        self.panel.current = None;
        self.panel.loading = false;
        let Some(f) = self.flight.take() else { return Ok(()) };
        let panel = &mut self.panel;
        match reply {
            Ok(Answer::List(items, installed)) => {
                panel.available = items.into_iter().filter(|i| access.allows(i)).collect();
                panel
                    .selected
                    .retain(|id| panel.available.iter().any(|i| i.job_id == *id));
                panel.installed = installed;
                panel.message = None;
            }
            Ok(Answer::Done(id, status)) => {
                panel.available.retain(|i| i.job_id != id);
                panel.selected.remove(&id);
                panel.installed = true;
                if matches!(f.request, Request::Manual(_)) {
                    panel.batch.finish(&id, status);
                } else {
                    panel.batch.record(&id, status);
                }
            }
            Ok(Answer::Missing) => {
                panel.installed = false;
                panel.message = Some("Для обработки установите и проверьте модуль распознавания.");
                if matches!(f.request, Request::Manual(_)) {
                    panel.batch.stopped = true;
                }
            }
            Ok(Answer::Idle) => (),
            Err(Error::Api(ApiError::Unauthorized)) => return Err(ApiError::Unauthorized),
            Err(_) if matches!(f.request, Request::Withdraw(_)) => (),
            Err(_) => {
                if matches!(f.request, Request::Refresh(_)) {
                    panel.available.clear();
                    panel.selected.clear();
                }
                panel.message = Some("Не удалось обновить очередь. Проверьте доступ и подключение.");
            }
        }
        Ok(())
    }

    fn next(
        &mut self,
        prefs: &QueueSettings,
        servers: &[ServerBrief],
        access: Access,
        now: Instant,
    ) -> Option<Request> {
        let auto = self.panel.hold.is_none()
            && !self.panel.batch.stopped
            && self.panel.batch.pending.is_empty()
            && self.panel.review.is_none();
        let available = |id: &str| servers.iter().any(|s| s.id == id);
        self.announced.retain(|id, _| available(id));
        if let Some(id) = self
            .announced
            .iter()
            .find_map(|(id, (s, _))| (!auto || Some(*s) != scope(prefs, id, access)).then(|| id.clone()))
        {
            self.announced.remove(&id);
            return Some(Request::Withdraw(id));
        }
        if std::mem::take(&mut self.refresh) {
            if access.direct() || self.tested {
                self.announced.clear();
            }
            self.panel.loading = true;
            return Some(Request::Refresh(servers.iter().map(|s| s.id.clone()).collect()));
        }
        while let Some(item) = self.panel.batch.next(self.panel.hold) {
            let request = Request::Manual(Box::new(item.clone()));
            if request.allowed(prefs, servers, access) {
                return Some(request);
            }
            let id = item.job_id.clone();
            self.panel.batch.finish(&id, Outcome::Finished(Step::Unavailable));
        }
        if !auto {
            return None;
        }
        let (id, s) = prefs
            .teams
            .keys()
            .filter(|id| available(id))
            .filter_map(|id| Some((id, scope(prefs, id, access)?)))
            .min_by_key(|(id, _)| self.announced.get(*id).map(|(_, t)| *t))?;
        if self.announced.get(id).is_some_and(|(_, due)| now < *due) {
            return None;
        }
        self.announced.insert(id.clone(), (s, now + Duration::from_secs(15)));
        Some(Request::Automatic(id.clone(), s))
    }
}

impl App {
    pub(in crate::app) fn open_queue(&mut self, settings: bool) {
        let Some(view) = &self.devices.view else { return };
        let q = &mut self.devices.queue;
        q.open = true;
        q.panel.options = self
            .settings
            .queues
            .get(&view.local.device_id())
            .cloned()
            .unwrap_or_default();
        q.panel.review = None;
        q.panel.tab = if settings { Tab::Options } else { Tab::Available };
        q.refresh = !settings;
    }

    pub(in crate::app) fn show_queue(&mut self, ui: &mut egui::Ui) -> bool {
        let access = self.devices.queue_access();
        let q = &mut self.devices.queue;
        if !q.open {
            return false;
        }
        match q.panel.show(ui, &self.known_servers, access) {
            Some(Action::Close) => {
                q.open = false;
                q.panel.review = None;
            }
            Some(Action::Refresh) => q.refresh = true,
            Some(Action::Return) => {
                if let Some(f) = &q.flight {
                    f.control.cancel();
                }
            }
            Some(Action::Save) => {
                if let Some(view) = &self.devices.view {
                    let mut options = q.panel.options.clone();
                    options
                        .teams
                        .retain(|id, m| m.enabled() && self.known_servers.iter().any(|s| s.id == *id));
                    self.settings.queues.insert(view.local.device_id(), options);
                    q.panel.message = Some("Настройки сохранены.");
                    self.save_settings();
                }
            }
            Some(Action::Install) => {
                q.open = false;
                self.devices.history.panel = None;
                if self.profile.is_none()
                    && let Some(account) = &self.account
                {
                    self.profile = Some(crate::ui::screens::profile::Profile::new(account.display_name.clone()));
                }
                if self.recognition.is_none() {
                    self.open_recognition();
                }
            }
            None => (),
        }
        true
    }

    pub(in crate::app) fn poll_queue(&mut self) -> Result<(), ApiError> {
        if !self.devices.can_queue() || self.forced_sign_out || self.settings.session_token.is_empty() {
            self.devices.queue = Pump::default();
            return Ok(());
        }
        let (Some(account), Some(view)) = (&self.account, &self.devices.view) else {
            return Ok(());
        };
        let defaults = QueueSettings::default();
        let prefs = self.settings.queues.get(&view.local.device_id()).unwrap_or(&defaults);
        let access = self.devices.queue_access();
        let q = &mut self.devices.queue;
        if !q.active(prefs) {
            return Ok(());
        }
        let call = self.commands.is_some();
        if call {
            q.open = false;
            q.panel.review = None;
            q.refresh = false;
        }
        q.panel.hold = q.monitor.sample(call).hold(prefs, q.panel.batch.paused);
        q.receive(prefs, &self.known_servers, access)?;
        self.ctx.request_repaint_after(if q.busy() {
            Duration::from_millis(200)
        } else {
            Duration::from_secs(2)
        });
        if q.flight.is_some()
            || self
                .recognition
                .as_ref()
                .is_some_and(crate::app::recognition::Setup::busy)
        {
            return Ok(());
        }
        let Some(dir) = dirs::data_local_dir() else {
            return Ok(());
        };
        let Some(request) = q.next(prefs, &self.known_servers, access, Instant::now()) else {
            return Ok(());
        };
        let root = dir.join(kiotalk_core::APP_NAME);
        let account = account.id.clone();
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let tested = !matches!(request, Request::Withdraw(_)) && std::mem::take(&mut q.tested);
        let control = Arc::new(Control::new(tested));
        let (tx, rx) = mpsc::channel();
        if request.processing() {
            q.panel.active = Some(Step::Searching);
        }
        q.flight = Some(Flight {
            control: control.clone(),
            request: request.clone(),
            rx,
        });
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            let peer = Peer::new(&root, &base, &token, &account, &control);
            if tx.send(request.run(&peer, access.direct())).is_ok() {
                ctx.request_repaint();
            }
        });
        Ok(())
    }
}

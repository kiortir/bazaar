//! Один запрос на профиль. При выходе сбрасываем и получателя, и разрешение на подпись.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Receiver, TryRecvError},
};

use kiotalk_publication::registration::Command;

mod delivery;
mod history;
mod inputs;
mod policy;
mod queue;
use super::App;
use crate::{
    api::{
        ApiError,
        devices::{self, Error, Outcome, View},
    },
    ui::screens::devices::{Action, KEY_ERROR, NOT_UPDATED, Panel},
};

#[derive(Default)]
pub(super) struct State {
    pub(super) queue: queue::Pump,
    cancel: Arc<AtomicBool>,
    reply: Option<Receiver<Outcome>>,
    recheck: Option<std::time::Instant>,
    panel: Option<Panel>,
    view: Option<View>,
    error: Option<&'static str>,
    delivery: delivery::Queue,
    history: history::Pump,
    inputs: inputs::Pump,
    policy: policy::Policy,
    pub(super) room_enabled: bool,
}

impl Drop for State {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl State {
    pub(super) fn can_sync(&self) -> bool {
        self.allowed() && self.view.as_ref().is_some_and(|v| v.history)
    }
    pub(super) fn can_read(&self) -> bool {
        self.allowed() && self.view.as_ref().is_some_and(|v| v.recent)
    }
    pub(super) fn can_process(&self) -> bool {
        self.allowed() && self.view.as_ref().is_some_and(|v| v.processing)
    }

    pub(super) fn can_transfer(&self) -> bool {
        self.can_process() && self.view.as_ref().is_some_and(|v| v.direct_transfer)
    }

    pub(super) fn can_queue(&self) -> bool {
        self.can_process() && self.view.as_ref().is_some_and(|v| v.queue)
    }

    pub(super) fn meetings_supported(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.meetings)
    }

    pub(super) fn registration_only(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.meetings && !view.processing)
    }

    pub(super) fn poll(&mut self) -> Result<(), ApiError> {
        let Some(rx) = &self.reply else {
            return Ok(());
        };
        let outcome = match rx.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err(Error::Api(ApiError::Unavailable)),
        };
        self.reply = None;
        self.error = None;
        match outcome {
            Ok(view) => {
                let was_active = self.allowed();
                self.view = view;
                if was_active && !self.allowed() {
                    self.cancel.store(true, Ordering::Release);
                    self.cancel = Arc::default();
                    self.delivery = delivery::Queue::default();
                    self.inputs = inputs::Pump::default();
                    self.history.forget();
                    self.room_enabled = false;
                }
                if self.view.is_none() {
                    self.panel = None;
                }
            }
            Err(Error::Api(ApiError::Unauthorized)) => return Err(ApiError::Unauthorized),
            Err(Error::Api(_) | Error::Conflict) => self.error = Some(NOT_UPDATED),
            Err(Error::Local) => self.error = Some(KEY_ERROR),
            Err(Error::Canceled) => {}
        }
        Ok(())
    }
}

impl App {
    pub(super) fn poll_device_settings(&mut self) -> Result<(), ApiError> {
        self.devices.poll()?;
        if let Some(at) = self.devices.recheck
            && self.devices.reply.is_none()
            && self.commands.is_none()
        {
            let now = std::time::Instant::now();
            if now >= at {
                self.request_devices(None);
            } else {
                self.ctx.request_repaint_after(at - now);
            }
        }
        Ok(())
    }

    pub(super) fn reset_devices(&mut self) {
        self.recognition = None;
        self.devices = State::default();
    }

    pub(super) fn start_devices(&mut self) {
        self.reset_devices();
        self.request_devices(None);
    }

    fn request_devices(&mut self, command: Option<Command>) {
        let Some(account) = &self.account else {
            return;
        };
        if self.devices.reply.is_some() || self.settings.session_token.is_empty() || self.forced_sign_out {
            return;
        }
        let account = account.id.clone();
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let cancel = self.devices.cancel.clone();
        let (tx, rx) = mpsc::channel();
        self.devices.recheck = Some(std::time::Instant::now() + std::time::Duration::from_secs(30));
        self.devices.reply = Some(rx);
        let ctx = self.ctx.clone();
        self.rt().spawn(async move {
            let outcome =
                tokio::task::spawn_blocking(move || devices::update(&base, &token, &account, command, &cancel))
                    .await
                    .unwrap_or(Err(Error::Api(ApiError::Unavailable)));
            if tx.send(outcome).is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub(super) fn open_devices(&mut self) {
        self.devices.panel = Some(Panel::default());
        self.request_devices(None);
    }

    pub(super) fn show_devices(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(profile) = self.profile.as_mut() else {
            self.devices.panel = None;
            return false;
        };
        let state = &mut self.devices;
        profile.devices_available = state.view.is_some() || state.error.is_some();
        let Some(panel) = &mut state.panel else {
            return false;
        };
        match panel.show(ui, state.view.as_ref(), state.reply.is_some(), state.error) {
            Some(Action::Back) => state.panel = None,
            Some(Action::Refresh) => self.open_devices(),
            Some(Action::Change(command)) => {
                state.panel = Some(Panel::default());
                self.request_devices(Some(command));
            }
            None => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testkit;

    #[test]
    fn logout_disables_signing_and_discards_late_replies() {
        let mut app = testkit::app();
        let (tx, rx) = mpsc::channel();
        app.devices.reply = Some(rx);
        app.devices.panel = Some(Panel::default());
        let old = app.devices.cancel.clone();
        app.sign_out_silently();
        assert!(old.load(Ordering::Acquire));
        assert!(tx.send(Err(Error::Api(ApiError::Unauthorized))).is_err());
        assert!(app.devices.panel.is_none());
        assert!(!app.devices.cancel.load(Ordering::Acquire));
        let _ = std::fs::remove_file(&app.settings_path);
    }
}

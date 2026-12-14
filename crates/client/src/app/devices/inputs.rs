//! Подготовка и продление источников в свободное время. Установленный
//! распознаватель не требуется. Возврат в звонок прерывает кодирование.

use crate::{
    api::{
        ApiError,
        devices::{Error, inputs::Inputs},
    },
    app::App,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(15);

#[derive(Default)]
pub(super) struct Pump {
    state: Inputs,
    cancel: Arc<AtomicBool>,
    reply: Option<Receiver<(Inputs, Result<(), Error>)>>,
    next: Option<Instant>,
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

impl Pump {
    pub(super) fn wake(&mut self) {
        self.next = None;
    }

    fn receive(&mut self) -> Result<bool, ApiError> {
        let Some(rx) = &self.reply else { return Ok(true) };
        let response = rx.try_recv();
        if matches!(response, Err(TryRecvError::Empty)) {
            return Ok(false);
        }
        self.reply = None;
        self.cancel = Arc::default();
        if let Ok((state, result)) = response {
            self.state = state;
            match result {
                Err(Error::Api(ApiError::Unauthorized)) => return Err(ApiError::Unauthorized),
                Err(Error::Canceled) => self.wake(),
                Err(Error::Api(ApiError::Unavailable)) => self.next = Some(Instant::now() + Duration::from_secs(45)),
                _ => (),
            }
        }
        Ok(true)
    }
}

impl App {
    pub(in crate::app) fn poll_inputs(&mut self) -> Result<(), ApiError> {
        if !self.devices.allowed()
            || !self.devices.view.as_ref().is_some_and(|v| v.inputs)
            || self.commands.is_some()
            || self.forced_sign_out
            || self.settings.session_token.is_empty()
        {
            let pump = &mut self.devices.inputs;
            if pump.reply.is_some() {
                pump.cancel.store(true, Ordering::Release);
            }
            pump.wake();
            return Ok(());
        }
        let Some(account) = &self.account else { return Ok(()) };
        let pump = &mut self.devices.inputs;
        if !pump.receive()? {
            return Ok(());
        }
        let now = Instant::now();
        if let Some(next) = pump.next.filter(|next| *next > now) {
            self.ctx.request_repaint_after(next - now);
            return Ok(());
        }
        let Some(dir) = dirs::data_local_dir() else {
            return Ok(());
        };
        let root = dir.join(kiotalk_core::APP_NAME);
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let account = account.id.clone();
        let cancel = pump.cancel.clone();
        let mut state = std::mem::take(&mut pump.state);
        let (tx, rx) = mpsc::channel();
        pump.reply = Some(rx);
        pump.next = Some(now + INTERVAL);
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            let result = state.poll(&root, &base, &token, &account, &cancel);
            if tx.send((state, result)).is_ok() {
                ctx.request_repaint();
            }
        });
        Ok(())
    }
}

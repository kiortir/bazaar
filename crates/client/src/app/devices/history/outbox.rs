//! Устройство автора обслуживает явные запросы на оригинал вне звонка.
//! Опрос не зависит от открытого экрана или наличия модуля распознавания.
use super::{ApiError, App, Arc, Duration, Error, Instant, Receiver, TryRecvError, mpsc};
use crate::api::devices::jobs::{Control, Step, remote::Peer};

#[derive(Default)]
pub(super) struct Pump {
    next: Option<Instant>,
    request: Option<Request>,
}

struct Request {
    control: Arc<Control>,
    reply: Receiver<Result<Step, Error>>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.control.close();
    }
}

impl App {
    pub(super) fn poll_original_outbox(&mut self) -> Result<(), ApiError> {
        if self.commands.is_some()
            || !self.devices.can_transfer()
            || !self.devices.view.as_ref().is_some_and(|v| v.original_transfer)
        {
            self.devices.history.outbox = Pump::default();
            return Ok(());
        }
        let Some(account) = &self.account else { return Ok(()) };
        let pump = &mut self.devices.history.outbox;
        if let Some(task) = &pump.request {
            let delay = match task.reply.try_recv() {
                Err(TryRecvError::Empty) => return Ok(()),
                Ok(Err(Error::Api(ApiError::Unauthorized))) => return Err(ApiError::Unauthorized),
                Ok(Ok(Step::Sent)) => 0,
                _ => 10,
            };
            pump.request = None;
            pump.next = Some(Instant::now() + Duration::from_secs(delay));
        }
        if let Some(wait) = pump.next.and_then(|next| next.checked_duration_since(Instant::now())) {
            self.ctx.request_repaint_after(wait);
            return Ok(());
        }
        let Some(dir) = dirs::data_local_dir() else {
            return Ok(());
        };
        let root = dir.join(kiotalk_core::APP_NAME);
        let account = account.id.clone();
        let token = self.settings.session_token.clone();
        let base = self.settings.service_url.clone();
        let control = Arc::new(Control::default());
        let (tx, reply) = mpsc::channel();
        pump.request = Some(Request {
            control: control.clone(),
            reply,
        });
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            let peer = Peer::new(&root, &base, &token, &account, &control);
            if tx
                .send(peer.send_pending_original(&tokio::runtime::Handle::current()))
                .is_ok()
            {
                ctx.request_repaint();
            }
        });
        Ok(())
    }
}

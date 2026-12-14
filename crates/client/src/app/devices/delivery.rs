//! Одна очередь на сессию. Писатель не ждёт сеть или ответ службы.
//! При выходе получатель уничтожается, а неотправленное остаётся в журнале.

use std::{
    collections::VecDeque,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use crate::{
    api::{
        ApiError,
        devices::{
            Error,
            sync::{Trigger, deliver},
        },
    },
    app::App,
    session::RecordingState,
    ui::screens::devices::{CHECKING, LOCAL_ONLY, LOCAL_RECORDING, SEALED, SECOND_AUTHOR, STARTED},
};
use kiotalk_publication::{meeting::State, registration::Status};

type ResultMessage = Result<Option<State>, Error>;

#[derive(Default)]
pub(super) struct Queue {
    pending: VecDeque<Trigger>,
    reply: Option<Receiver<ResultMessage>>,
    retry: Option<Instant>,
    recovered: bool,
    recover_at: Option<Instant>,
}

impl super::State {
    pub(super) fn allowed(&self) -> bool {
        self.view
            .as_ref()
            .is_some_and(|v| v.items.iter().any(|d| d.keys == v.local && d.status == Status::Active))
    }
}

impl App {
    pub(in crate::app) fn queue_registration(&mut self, state: &RecordingState) {
        if !self.devices.room_enabled {
            if matches!(state, RecordingState::Active { .. }) {
                self.toasts.push(crate::ui::screens::room::LOCAL_RECORDING_ONLY.into());
            }
            return;
        }
        let event = match state {
            RecordingState::Idle => return,
            RecordingState::Active { folder, .. } => {
                if self.devices.meetings_supported() {
                    self.toasts.push(
                        if self.devices.allowed() {
                            LOCAL_RECORDING
                        } else {
                            LOCAL_ONLY
                        }
                        .into(),
                    );
                }
                Trigger::Started(folder.clone())
            }
            RecordingState::Finished(folder) => Trigger::Finished(folder.clone()),
            RecordingState::Incomplete(folder) => Trigger::Incomplete(folder.clone()),
        };
        let queue = &mut self.devices.delivery;
        if !matches!(event, Trigger::Started(_)) {
            // Пока не отправленный старт будет доставлен вместе с концом.
            if queue.reply.is_none() {
                queue.pending.retain(|p| !matches!(p, Trigger::Started(_)));
                queue.retry = None;
            }
        }
        queue.pending.push_back(event);
    }

    pub(in crate::app) fn poll_delivery(&mut self) -> Result<(), ApiError> {
        if !self.devices.allowed() || !self.devices.meetings_supported() {
            return Ok(());
        }
        let Some(account) = &self.account else {
            return Ok(());
        };
        let queue = &mut self.devices.delivery;
        if let Some(rx) = &queue.reply {
            let result = match rx.try_recv() {
                Ok(value) => value,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => Err(Error::Local),
            };
            queue.reply = None;
            if matches!(result, Ok(Some(State::Preparing | State::Queued | State::Verifying))) {
                self.devices.inputs.wake();
            }
            let message = queue.finish(&result)?;
            if let Some(message) = message {
                self.toasts.push(message.into());
            }
        }
        if !queue.recovered || queue.recover_at.is_some_and(|at| Instant::now() >= at) {
            queue.recovered = true;
            queue.recover_at = None;
            queue.pending.push_back(Trigger::Recover);
        }
        if queue.retry.is_some_and(|by| Instant::now() < by) {
            return Ok(());
        }
        let Some(trigger) = queue.pending.front().cloned() else {
            return Ok(());
        };
        let Some(dir) = dirs::data_local_dir() else {
            return Ok(());
        };
        let root = dir.join(kiotalk_core::APP_NAME);
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let account = account.id.clone();
        let cancel = self.devices.cancel.clone();
        let (tx, rx) = mpsc::channel();
        queue.reply = Some(rx);
        let ctx = self.ctx.clone();
        self.rt().spawn(async move {
            let result =
                tokio::task::spawn_blocking(move || deliver(&root, &base, &token, &account, &cancel, &trigger))
                    .await
                    .unwrap_or(Err(Error::Local));
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
        Ok(())
    }
}

impl Queue {
    fn finish(&mut self, result: &ResultMessage) -> Result<Option<&'static str>, ApiError> {
        let Some(trigger) = self.pending.pop_front() else {
            return Ok(None);
        };
        let retried = self.retry.take().is_some();
        let recovering = matches!(trigger, Trigger::Recover);
        let message = match result {
            Err(Error::Api(ApiError::Unauthorized)) => return Err(ApiError::Unauthorized),
            Err(Error::Conflict) => Some(SECOND_AUTHOR),
            Ok(Some(State::Recording)) => Some(STARTED),
            Ok(Some(State::Preparing | State::Queued)) => Some(SEALED),
            Ok(Some(State::Verifying)) => Some(CHECKING),
            Ok(Some(State::Incomplete)) | Err(Error::Canceled) => None,
            Ok(None) if recovering => None,
            Err(_) | Ok(None) => {
                if matches!(result, Err(Error::Api(ApiError::Unavailable))) {
                    // Закрытые файлы останутся в журнале. Сеть может восстановиться
                    // через несколько минут без повторного входа.
                    self.recover_at = Some(Instant::now() + Duration::from_secs(60));
                }
                if !retried && self.pending.is_empty() {
                    self.retry = Some(Instant::now() + Duration::from_secs(2));
                    self.pending.push_front(trigger);
                }
                (!retried).then_some(LOCAL_RECORDING)
            }
        };
        Ok(message.filter(|_| !recovering))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn outage_retries_silently_then_recovers_from_the_journal() {
        let mut queue = Queue::default();
        queue.pending.push_back(Trigger::Finished("folder".into()));
        let failure = Err(Error::Api(ApiError::Unavailable));
        assert_eq!(queue.finish(&failure), Ok(Some(LOCAL_RECORDING)));
        assert!(queue.retry.is_some());
        assert_eq!(queue.finish(&failure), Ok(None));
        assert!(queue.pending.is_empty());
        assert!(queue.recover_at.is_some());
    }
}

//! Один запрос на комнату. При смене комнаты старый канал уничтожается.
use kiotalk_publication::worker::Notice;
use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{Duration, Instant},
};

use crate::{
    api::{
        ApiError,
        devices::{self, Error},
    },
    app::{App, Screen, ServerView},
    meetings::journal::Journal,
};

const PERIOD: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct Policy {
    journal: Option<Journal>,
    hash: Option<String>,
    reply: Option<Receiver<Result<Notice, Error>>>,
    next: Option<Instant>,
}

impl super::State {
    pub(in crate::app) fn join_policy(&mut self, journal: Option<Journal>) {
        self.policy = Policy {
            journal,
            ..Default::default()
        };
    }

    pub(in crate::app) fn refresh_policy(&mut self) {
        self.policy.next = None;
    }

    pub(in crate::app) fn freeze_policy(&self) {
        if let Some(journal) = &self.policy.journal {
            journal.set_policy(self.policy.hash.clone());
        }
    }

    pub(in crate::app) fn workers_supported(&self) -> bool {
        self.room_enabled && self.view.as_ref().is_some_and(|view| view.workers)
    }
}

impl App {
    pub(in crate::app) fn poll_policy(&mut self) -> Result<(), ApiError> {
        let Screen::Server(state) = &mut self.screen else {
            return Ok(());
        };
        let ServerView::Room(room) = &mut state.view else {
            return Ok(());
        };
        if !self.devices.workers_supported() {
            return Ok(());
        }
        let policy = &mut self.devices.policy;
        if let Some(rx) = &policy.reply {
            let result = match rx.try_recv() {
                Ok(value) => value,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => Err(Error::Local),
            };
            policy.reply = None;
            room.policy_unknown = result.is_err();
            room.helpers.clear();
            policy.hash = None;
            match result {
                Ok(notice) => {
                    if !notice.recording && !notice.items.is_empty() {
                        policy.hash = Some(notice.fingerprint);
                    }
                    room.helpers = notice
                        .items
                        .into_iter()
                        .map(|entry| format!("{} · {}", entry.display_name, entry.computer))
                        .collect();
                }
                Err(Error::Api(ApiError::Unauthorized)) => return Err(ApiError::Unauthorized),
                Err(_) => {}
            }
        }
        if let Some(next) = policy.next
            && next > Instant::now()
        {
            self.ctx
                .request_repaint_after(next.saturating_duration_since(Instant::now()));
            return Ok(());
        }
        let server = state.id.clone();
        let room_id = room.info.id.clone();
        let base = self.settings.service_url.clone();
        let token = self.settings.session_token.clone();
        let (tx, rx) = mpsc::channel();
        policy.reply = Some(rx);
        policy.next = Some(Instant::now() + PERIOD);
        let ctx = self.ctx.clone();
        self.rt().spawn(async move {
            let result = tokio::task::spawn_blocking(move || devices::notice(&base, &token, &server, &room_id))
                .await
                .unwrap_or(Err(Error::Local));
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
        Ok(())
    }
}

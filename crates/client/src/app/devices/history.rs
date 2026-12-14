//! Один последовательный поток чтения на профиль. При выходе получатель
//! уничтожается вместе с поиском, списком уведомлений и правом на запись.
mod agents;
mod grants;
mod outbox;
mod playback;
use crate::{
    api::{
        ApiError,
        devices::{
            Error,
            jobs::history::{History, Snapshot, Update},
        },
    },
    app::App,
    ui::screens::meetings::{Action, Browser, View},
};
use kiotalk_core::transcript::export::{Format, render};
use std::{
    collections::VecDeque,
    io::Write,
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

const DENIED: &str = "Нет доступа к истории. Проверьте подтверждение этого компьютера в профиле.";
const FAILED: &str = "Не удалось обновить историю. Проверьте подключение и повторите попытку.";
const TEXT_ERROR: &str = "Не удалось получить или проверить текст. Обновите встречу.";
const SAVED: &str = "Файл сохранён.";
const NOT_SAVED: &str = "Не удалось сохранить файл. Проверьте место на диске и права на запись.";

#[derive(Default)]
pub(super) struct Pump {
    agents: agents::State,
    outbox: outbox::Pump,
    grants: Option<grants::Task>,
    player: Option<playback::Player>,
    source: Option<Arc<History>>,
    reply: Option<Receiver<Result<Update, Error>>>,
    next: Option<Instant>,
    snapshot: Arc<Snapshot>,
    pub(super) panel: Option<Browser>,
    notices: VecDeque<String>,
    offline: bool,
    error: Option<&'static str>,
    force: bool,
}

impl Drop for Pump {
    fn drop(&mut self) {
        self.agents = agents::State::default();
        if let Some(source) = &self.source {
            source.close();
        }
    }
}

impl Pump {
    pub(super) fn forget(&mut self) {
        if let Some(source) = &self.source {
            source.forget();
        }
        *self = Self::default();
    }
    fn open(&mut self, id: Option<String>) {
        self.panel.get_or_insert_with(Browser::default).open(id);
        self.next = None;
    }
    fn receive(&mut self) -> Result<(), ApiError> {
        let Some(rx) = &self.reply else { return Ok(()) };
        let result = match rx.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Disconnected) => Err(Error::Local),
            Err(TryRecvError::Empty) => return Ok(()),
        };
        self.reply = None;
        match result {
            Ok(update) => {
                self.snapshot = update.snapshot;
                self.offline = update.offline;
                self.error = update.text_error.then_some(TEXT_ERROR);
                self.notices.extend(update.notices);
                self.notices.retain(|id| {
                    self.snapshot
                        .rows
                        .get(id)
                        .and_then(|m| m.version.as_ref())
                        .is_some_and(|v| v.has_key)
                });
            }
            Err(Error::Api(ApiError::Unauthorized)) => return Err(ApiError::Unauthorized),
            Err(Error::Api(ApiError::Rejected)) => {
                self.forget();
                self.error = Some(DENIED);
            }
            Err(_) => {
                self.snapshot = Arc::default();
                self.notices.clear();
                self.error = Some(FAILED);
                if self.next.is_some() {
                    self.next = Some(Instant::now() + Duration::from_secs(45));
                }
            }
        }
        Ok(())
    }

    fn notify(&mut self, ctx: &egui::Context) {
        let Some(id) = self.notices.front() else { return };
        let Some(m) = self.snapshot.rows.get(id) else { return };
        let (open, close) = egui::Area::new(egui::Id::unique("history-ready"))
            .anchor(egui::Align2::RIGHT_TOP, [-18.0, 18.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style())
                    .show(ui, |ui| {
                        ui.set_max_width(305.0);
                        ui.strong("Расшифровка готова");
                        ui.add(egui::Label::new(format!("{} · {}", m.server, m.room)).truncate());
                        ui.horizontal(|ui| (ui.button("Открыть").clicked(), ui.button("Скрыть").clicked()))
                            .inner
                    })
                    .inner
            })
            .inner;
        if open || close {
            let id = self.notices.pop_front();
            if open {
                self.open(id);
            }
        }
    }
}

fn save(frame: &eframe::Frame, format: Format, text: &kiotalk_core::transcript::Transcript) -> Option<&'static str> {
    let ext = format.extension();
    let path = rfd::FileDialog::new()
        .set_title("Сохранить расшифровку")
        .set_file_name(format!("Встреча.{ext}"))
        .add_filter(ext.to_uppercase(), &[ext])
        .set_parent(frame)
        .save_file()?;
    let Some(dir) = path.parent() else {
        return Some(NOT_SAVED);
    };
    let Ok(data) = render(text, format) else {
        return Some(NOT_SAVED);
    };
    let saved = tempfile::NamedTempFile::new_in(dir).and_then(|mut file| {
        file.write_all(data.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(&path).map_err(|e| e.error)
    });
    Some(if saved.is_ok() { SAVED } else { NOT_SAVED })
}

impl App {
    pub(in crate::app) fn open_meetings(&mut self) {
        if self.commands.is_none() && self.devices.can_sync() {
            self.devices.history.open(None);
        }
    }

    pub(in crate::app) fn poll_history(&mut self) -> Result<(), ApiError> {
        if !self.devices.can_sync() || self.forced_sign_out || self.settings.session_token.is_empty() {
            self.devices.history = Pump::default();
            return Ok(());
        }
        self.poll_original_outbox()?;
        let (Some(account), Some(view)) = (&self.account, &self.devices.view) else {
            return Ok(());
        };
        let pump = &mut self.devices.history;
        pump.receive()?;
        if !view.agents {
            pump.agents = agents::State::default();
        }
        pump.agents.prune();
        if self.commands.is_some() {
            pump.agents.close_panel();
            pump.grants = None;
            pump.player = None;
            pump.panel = None;
            return Ok(());
        }
        pump.poll_grants()?;
        if pump.error == Some(DENIED) || pump.reply.is_some() || pump.next.is_some_and(|next| Instant::now() < next) {
            return Ok(());
        }
        let Some(root) = dirs::data_local_dir().map(|d| d.join(kiotalk_core::APP_NAME)) else {
            return Ok(());
        };
        let source = pump
            .source
            .get_or_insert_with(|| {
                Arc::new(History::new(
                    &root,
                    &self.settings.service_url,
                    &account.id,
                    &view.local.device_id(),
                ))
            })
            .clone();
        let token = self.settings.session_token.clone();
        let open = pump.panel.as_ref().and_then(|p| p.selected.clone());
        let force = std::mem::take(&mut pump.force);
        let (tx, rx) = mpsc::channel();
        pump.reply = Some(rx);
        pump.next = Some(Instant::now() + Duration::from_secs(if pump.offline { 45 } else { 15 }));
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            if tx.send(source.update(&token, open.as_deref(), force)).is_ok() {
                ctx.request_repaint();
            }
        });
        Ok(())
    }

    pub(in crate::app) fn show_meetings(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) -> bool {
        if self.commands.is_some() || self.forced_sign_out || !self.devices.can_sync() {
            return false;
        }
        if self.show_agents(ui) || self.show_queue(ui) {
            return true;
        }
        let enabled = self.devices.can_queue();
        let access = self.devices.view.as_ref().is_some_and(|v| v.audio_grants);
        let revision_retry = self.devices.view.as_ref().is_some_and(|v| v.revision_retry);
        let direct = self.devices.can_transfer() && self.devices.view.as_ref().is_some_and(|v| v.original_transfer);
        let pump = &mut self.devices.history;
        if self.profile.is_none() && pump.panel.is_none() {
            pump.notify(ui.ctx());
        }
        let Some(panel) = &mut pump.panel else {
            return false;
        };
        panel.queue_enabled = enabled;
        panel.agents_enabled = self.devices.view.as_ref().is_some_and(|v| v.agents);
        let mut find_copy = false;
        if access
            && let Some(m) = panel.selected.as_ref().and_then(|id| pump.snapshot.rows.get(id))
            && let Some(account) = self.account.as_ref()
            && !matches!(m.state.as_str(), "recording" | "verifying" | "preparing")
            && (m.state != "incomplete" || (revision_retry && m.author.account_id == account.id))
        {
            find_copy = panel.access.is_none() && m.author.account_id != account.id;
            let grants = panel.access.get_or_insert_with(Default::default);
            grants.direct = direct;
            grants.revision_retry = revision_retry;
            grants.recipient = (m.author.account_id != account.id).then(|| account.id.clone());
        } else {
            panel.access = None;
            pump.grants = None;
        }
        let text = panel.selected.as_deref().and_then(|id| pump.snapshot.text(id));
        if let Some(done) = pump.player.as_ref().and_then(|p| p.poll(text)) {
            pump.player = None;
            panel.message = done.err();
        }
        let has_copy = panel.access.as_ref().is_some_and(|p| p.local.is_some());
        panel.playback = text
            .zip(self.account.as_ref())
            .filter(|(t, a)| t.revision.author_id == a.id || has_copy)
            .map(|_| pump.player.is_some());
        let view = View {
            snapshot: &pump.snapshot,
            offline: pump.offline,
            busy: pump.reply.is_some(),
            error: pump.error,
        };
        match panel.show(ui, &view) {
            Some(Action::Agents) => pump.agents.open(),
            Some(Action::Grants(change)) => self.change_grants(change),
            Some(Action::Queue) => self.open_queue(false),
            Some(Action::Close) => {
                pump.grants = None;
                pump.player = None;
                pump.panel = None;
            }
            Some(Action::Stop) => {
                if panel.selected.is_none() {
                    pump.grants = None;
                }
                pump.player = None;
                panel.message = None;
            }
            Some(Action::Play(index)) => {
                if let Some(account) = &self.account
                    && let Some(clip) = text.and_then(|t| playback::Clip::selected(t, index, &account.id, has_copy))
                {
                    panel.message = None;
                    let player = playback::Player::start(
                        clip,
                        self.settings.service_url.clone(),
                        account.id.clone(),
                        self.ctx.clone(),
                        self.rt().handle(),
                    );
                    self.devices.history.player = Some(player);
                }
            }
            Some(Action::Open(id)) => pump.open(Some(id)),
            Some(Action::Refresh) => {
                pump.error = None;
                pump.force = true;
                pump.next = None;
            }
            Some(Action::Export(format)) => {
                if let Some(text) = panel.selected.as_ref().and_then(|id| pump.snapshot.text(id)) {
                    panel.message = save(frame, format, text);
                }
            }
            None if find_copy => self.change_grants(crate::ui::screens::meetings::access::Change::Find),
            None => (),
        }
        true
    }
}

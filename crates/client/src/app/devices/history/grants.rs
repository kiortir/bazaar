//! Подписание команд и проверка WAV идут в фоне только для открытой встречи.
use super::{ApiError, App, Arc, Error, Receiver, TryRecvError, mpsc};
use crate::{
    api::devices::jobs::{Control, remote::Peer},
    ui::screens::meetings::access::{Change, Operation, Panel},
};
use kiotalk_publication::meeting::AudioPermit;
use std::path::PathBuf;

enum Reply {
    Restored,
    List(Vec<AudioPermit>),
    Local(PathBuf),
    Missing,
    Sent,
    Queued,
}

pub(super) struct Task {
    meeting: String,
    control: Arc<Control>,
    rx: Receiver<Result<Reply, Error>>,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.control.close();
    }
}

fn select_destination(recording: Option<&String>) -> Option<(String, PathBuf)> {
    let recording = recording?;
    let parent = rfd::FileDialog::new()
        .set_title("Где создать папку с восстановленной записью для команды?")
        .pick_folder()?;
    Some((recording.clone(), parent))
}

impl App {
    pub(super) fn change_grants(&mut self, change: Change) {
        let pump = &mut self.devices.history;
        let Some(browser) = pump.panel.as_mut() else { return };
        let (Some(account), Some(panel), Some(id)) = (&self.account, &mut browser.access, browser.selected.clone())
        else {
            return;
        };
        if matches!(change, Change::Cancel) {
            if let Some(task) = &pump.grants {
                task.control.cancel();
                return;
            }
            *panel = Panel::default();
            return;
        }
        let Some(meeting) = pump.snapshot.rows.get(&id) else {
            return;
        };
        if pump.grants.is_some()
            || match &change {
                Change::Restore => {
                    meeting.author.account_id != account.id || !panel.revision_retry || meeting.state != "incomplete"
                }
                Change::Retry(_, _) => meeting.author.account_id != account.id || !panel.revision_retry,
                Change::Allow(target) => {
                    !panel.direct
                        || meeting.author.account_id != account.id
                        || !meeting.participants.iter().any(|p| p.account_id == *target)
                }
                Change::Revoke(_) => meeting.author.account_id != account.id,
                Change::PermitSource(_, enabled) => {
                    meeting.author.account_id != account.id || (*enabled && !panel.direct)
                }
                Change::Share(_) | Change::Download(_) => !panel.direct || meeting.author.account_id == account.id,
                _ => false,
            }
        {
            return;
        }
        let Some(dir) = dirs::data_local_dir() else { return };
        let recovery = if matches!(change, Change::Restore) {
            let Some(destination) = select_destination(meeting.restore_recording_id.as_ref()) else {
                return;
            };
            Some(destination)
        } else {
            None
        };
        let root = dir.join(kiotalk_core::APP_NAME);
        let account = account.id.clone();
        let token = self.settings.session_token.clone();
        let base = self.settings.service_url.clone();
        let control = Arc::new(Control::default());
        let (tx, rx) = mpsc::channel();
        panel.operation = Some(match &change {
            Change::Restore => Operation::Restoring,
            Change::Retry(..) => Operation::Retry,
            Change::Share(_) => Operation::Sharing,
            _ => Operation::Access,
        });
        panel.progress = None;
        panel.error = None;
        pump.grants = Some(Task {
            meeting: id.clone(),
            control: control.clone(),
            rx,
        });
        let ctx = self.ctx.clone();
        self.rt().spawn_blocking(move || {
            let peer = Peer::new(&root, &base, &token, &account, &control);
            let result = match change {
                Change::Restore => recovery
                    .ok_or(Error::Local)
                    .and_then(|(rec, parent)| peer.restore_meeting(&id, &rec, &parent))
                    .map(|_| Reply::Restored),
                Change::Retry(revision, action) => peer.retry(&id, revision, action).map(|_| Reply::Queued),
                Change::Find => peer.find_copy(&id).map(|p| p.map_or(Reply::Missing, Reply::Local)),
                Change::List => peer.originals(&id).map(Reply::List),
                Change::PermitSource(grant, allowed) => peer.permit_source(&id, &grant, allowed).map(Reply::List),
                Change::Share(permission) => peer
                    .share_copy(&id, &permission, &tokio::runtime::Handle::current())
                    .and_then(|step| {
                        if step == crate::api::devices::jobs::Step::Sent {
                            Ok(Reply::Sent)
                        } else {
                            Err(Error::Conflict)
                        }
                    }),
                Change::Download(grant) => peer
                    .download_original(&id, &grant, &tokio::runtime::Handle::current())
                    .map(Reply::Local),
                Change::Allow(who) => peer.allow_original(&id, &who).map(Reply::List),
                Change::Revoke(who) => peer.revoke_original(&id, &who).map(Reply::List),
                Change::Cancel => return,
            };
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
    }
}

impl super::Pump {
    pub(super) fn poll_grants(&mut self) -> Result<(), ApiError> {
        let Some(task) = &self.grants else { return Ok(()) };
        let Some(browser) = self
            .panel
            .as_mut()
            .filter(|b| b.selected.as_ref() == Some(&task.meeting))
        else {
            self.grants = None;
            return Ok(());
        };
        let Some(panel) = browser.access.as_mut() else {
            self.grants = None;
            return Ok(());
        };
        panel.progress = Some(task.control.step());
        let reply = match task.rx.try_recv() {
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err(Error::Local),
            Ok(reply) => reply,
        };
        self.grants = None;
        let operation = panel.operation.take();
        panel.allowed = None;
        match reply {
            Ok(Reply::List(list)) => {
                panel.allowed = Some(list.into_iter().map(|i| (i.account_id.clone(), i)).collect());
            }
            Ok(Reply::Sent) => browser.message = Some("Дорожки переданы для распознавания."),
            Ok(Reply::Restored) => {
                self.force = true;
                self.next = None;
                browser.message = Some("Копия сохранена. Служба проверяет состав встречи.");
            }
            Ok(Reply::Queued) => {
                self.force = true;
                self.next = None;
                browser.message = Some("Встреча добавлена в очередь распознавания.");
            }
            Ok(Reply::Missing) => (),
            Ok(Reply::Local(path)) => panel.local = Some(path),
            Err(Error::Api(ApiError::Unauthorized)) => return Err(ApiError::Unauthorized),
            Err(Error::Canceled) => panel.error = Some("Операция отменена."),
            Err(Error::Local) if operation == Some(Operation::Restoring) => {
                panel.error = Some(
                    "Не удалось проверить дорожки или сохранить копию. Выберите папку вне исходной записи и проверьте свободное место.",
                );
            }
            Err(_) if operation == Some(Operation::Restoring) => {
                self.next = None;
                panel.error = Some(
                    "Служба не подтвердила восстановление. После восстановления связи повторите запрос на этом компьютере.",
                );
            }
            Err(_) if operation == Some(Operation::Retry) => {
                self.next = None;
                panel.error =
                    Some("Не удалось подтвердить повторную обработку. Обновите встречу и проверьте состояние очереди.");
            }
            Err(_) if operation == Some(Operation::Sharing) => {
                panel.error =
                    Some("Не удалось передать дорожки. Проверьте копию, разрешение автора и состояние встречи.");
            }
            Err(_) if panel.progress == Some(crate::api::devices::jobs::Step::Space) => {
                panel.error = Some("Для оригинала и проверки копии недостаточно свободного места.");
            }
            Err(_) if panel.recipient.is_some() => {
                panel.error = Some("Не удалось получить WAV. Проверьте разрешение и доступность компьютера автора.");
            }
            Err(Error::Local) => {
                panel.error = Some("Не удалось проверить WAV. Откройте встречу на компьютере с записью.");
            }
            Err(_) => panel.error = Some("Не удалось подтвердить доступ к оригиналу. Обновите список разрешений."),
        }
        Ok(())
    }
}

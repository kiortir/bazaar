//! Вручную сверяем отпечаток и код с экраном второго компьютера.

use kiotalk_publication::registration::{Command, Registered, Status};
use kiotalk_publication::worker::{Consent, Decision, Offer, Status as WorkerStatus};

use crate::{
    api::devices::View,
    ui::{theme, widgets},
};

const LAST_DEVICE: &str =
    "Это последний подтверждённый компьютер. После отзыва вы не сможете подтверждать новые устройства.";
const REVOKE_NOTE: &str =
    "Этот компьютер больше не получит ключи расшифровок. Сохранённые копии останутся у владельца.";
const CONFIRM_REVOKE: &str = "Подтвердить отзыв";
const ENTER_CODE: &str = "Откройте «Устройства» на новом компьютере и введите его код.";
const HINT: &str = "6 цифр";
const MATCHED: &str = "Отпечатки на обоих экранах совпадают";
const WRONG_CODE: &str = "Код не совпадает";
const CONFIRM: &str = "Подтвердить";
const CANCEL: &str = "Отмена";
const HERE: &str = "Этот компьютер";
const NO_ACTIVE: &str = "Нет подтверждённых компьютеров. Пароль не восстановит старые ключи. При наличии записи автор сможет распознать её заново.";
const CODE: &str = "Код";
const HOW_TO_APPROVE: &str =
    "Откройте «Устройства» на подтверждённом компьютере. После подтверждения обновите список здесь.";
const REVOKED_NOTE: &str = "Доступ отозван. Повторный вход не вернёт доступ к расшифровкам.";
const COMPARE: &str = "Сверить код";
const REVOKE_HERE: &str = "Отозвать этот компьютер";
const REVOKE: &str = "Отозвать";
const DEVICES: &str = "Устройства";
const PURPOSE: &str = "Для доступа к расшифровкам встреч";
const BACK: &str = "Назад";
const LOADING: &str = "Обновляем список…";
const REFRESH: &str = "Обновить";
const ACTIVE: &str = "Подтверждён";
const PENDING: &str = "Ожидает подтверждения";
const REVOKED: &str = "Доступ отозван";
const HELP: &str = "Помогать командам";
const HELP_NOTE: &str = "Этот компьютер сможет обрабатывать записи других встреч команды. Во время обработки здесь будут доступны аудио и промежуточный текст.";
const ACCEPT_HELP: &str = "Разрешить на этом компьютере";
const PAUSE_HELP: &str = "Приостановить";
const RESUME_HELP: &str = "Возобновить";
const END_HELP: &str = "Отказаться";
const HELP_PENDING: &str = "Ждёт вашего решения";
const HELP_ACTIVE: &str = "Помощь разрешена";
const HELP_PAUSED: &str = "На паузе";

pub(crate) const NOT_UPDATED: &str = "Не удалось обновить устройства. Повторите запрос.";
pub(crate) const LOCAL_RECORDING: &str = "Запись на этом компьютере. Ждём подтверждения службы.";
pub(crate) const SECOND_AUTHOR: &str = "В комнате уже есть общая запись. Ваша копия останется на этом компьютере.";
pub(crate) const CHECKING: &str = "Служба проверяет состав встречи. Общая расшифровка пока недоступна.";
pub(crate) const STARTED: &str = "Служба подтвердила начало общей записи.";
pub(crate) const SEALED: &str = "Запись завершена. Служба подтвердила состав встречи.";
pub(crate) const LOCAL_ONLY: &str = "Для общей записи нужен подтверждённый компьютер. Локальная запись продолжается.";
pub(crate) const KEY_ERROR: &str = "Windows не смогла открыть или сохранить ключи этого профиля.";

pub(crate) enum Action {
    Refresh,
    Change(Command),
    Back,
}

#[derive(Default)]
pub(crate) struct Panel {
    selected: Option<String>,
    code: String,
    checked: bool,
    revoking: bool,
}

impl Panel {
    fn confirmed(&self, item: &Registered) -> Option<Command> {
        if self.selected.as_deref() != Some(&item.device_id) || item.status == Status::Revoked {
            return None;
        }
        let target = item.device_id.clone();
        let version = item.version;
        if self.revoking {
            return Some(Command::Revoke { target, version });
        }
        (item.status == Status::Pending && self.checked && self.code == item.keys.code()).then(|| Command::Approve {
            target,
            fingerprint: item.keys.fingerprint(),
            version,
        })
    }

    fn confirmation(&mut self, ui: &mut egui::Ui, item: &Registered, last: bool) -> Option<Action> {
        let button = if self.revoking {
            ui.colored_label(theme::RED_TEXT, if last { LAST_DEVICE } else { REVOKE_NOTE });
            CONFIRM_REVOKE
        } else {
            ui.label(ENTER_CODE);
            ui.add(
                egui::TextEdit::singleline(&mut self.code)
                    .char_limit(6)
                    .desired_width(100.0)
                    .hint_text(HINT),
            );
            ui.checkbox(&mut self.checked, MATCHED);
            if self.code.chars().count() == 6 && self.code != item.keys.code() {
                ui.colored_label(theme::RED_TEXT, WRONG_CODE);
            }
            CONFIRM
        };
        let command = self.confirmed(item);
        ui.horizontal(|ui| {
            if ui.add_enabled(command.is_some(), egui::Button::new(button)).clicked() {
                return command.map(Action::Change);
            }
            if widgets::button(ui, CANCEL).clicked() {
                *self = Self::default();
            }
            None
        })
        .inner
    }

    fn list(&mut self, ui: &mut egui::Ui, view: &View) -> Option<Action> {
        let local = view.items.iter().find(|d| d.keys == view.local)?;
        let active = view.items.iter().filter(|d| d.status == Status::Active).count();
        ui.strong(format!("{HERE} · {}", label(local.status)));
        fingerprint(ui, local);
        match local.status {
            Status::Pending if active == 0 => {
                ui.label(NO_ACTIVE);
            }
            Status::Pending => {
                ui.heading(format!("{CODE}  {}", local.keys.code()));
                ui.label(HOW_TO_APPROVE);
            }
            Status::Revoked => {
                ui.label(REVOKED_NOTE);
            }
            Status::Active if !view.offers.is_empty() => {
                ui.separator();
                ui.strong(HELP);
                ui.label(HELP_NOTE);
                for offer in &view.offers {
                    if let Some(change) = worker(ui, offer, &local.device_id) {
                        return Some(Action::Change(change));
                    }
                }
                ui.separator();
            }
            Status::Active => {}
        }
        ui.add_space(6.0);
        for item in std::iter::once(local).chain(view.items.iter().filter(|d| d.keys != view.local)) {
            let here = item.keys == view.local;
            if !here {
                ui.separator();
                ui.strong(label(item.status));
                fingerprint(ui, item);
            }
            if local.status != Status::Active || item.status == Status::Revoked {
                continue;
            }
            if self.selected.as_deref() == Some(&item.device_id) {
                let action = self.confirmation(ui, item, active == 1 && item.status == Status::Active);
                if action.is_some() {
                    return action;
                }
            } else {
                ui.horizontal(|ui| {
                    if item.status == Status::Pending && widgets::button(ui, COMPARE).clicked() {
                        *self = Self {
                            selected: Some(item.device_id.clone()),
                            ..Self::default()
                        };
                    }
                    if widgets::button(ui, if here { REVOKE_HERE } else { REVOKE }).clicked() {
                        *self = Self {
                            selected: Some(item.device_id.clone()),
                            revoking: true,
                            ..Self::default()
                        };
                    }
                });
            }
        }
        None
    }

    pub(crate) fn show(
        &mut self,
        ui: &mut egui::Ui,
        view: Option<&View>,
        busy: bool,
        error: Option<&str>,
    ) -> Option<Action> {
        let mut action = None;
        let modal = egui::Modal::new(egui::Id::unique("devices-dialog")).show(ui.ctx(), |ui| {
            ui.set_width(460.0);
            ui.heading(DEVICES);
            ui.label(PURPOSE);
            ui.separator();
            if let Some(message) = error {
                ui.colored_label(theme::RED_TEXT, message);
            }
            if let Some(view) = view {
                ui.add_enabled_ui(!busy && error.is_none(), |ui| {
                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                        action = self.list(ui, view);
                    });
                });
            }
            ui.separator();
            ui.horizontal(|ui| {
                if widgets::button(ui, BACK).clicked() {
                    action = Some(Action::Back);
                }
                if busy {
                    ui.spinner();
                    ui.label(LOADING);
                } else if widgets::button(ui, REFRESH).clicked() {
                    action = Some(Action::Refresh);
                }
            });
        });
        if modal.should_close() {
            Some(Action::Back)
        } else {
            action
        }
    }
}

fn label(status: Status) -> &'static str {
    match status {
        Status::Active => ACTIVE,
        Status::Pending => PENDING,
        Status::Revoked => REVOKED,
    }
}

fn fingerprint(ui: &mut egui::Ui, item: &Registered) {
    let hash = item.keys.fingerprint();
    ui.label(
        egui::RichText::new(format!("{}\n{}", &hash[..32], &hash[32..]))
            .monospace()
            .small(),
    );
}

fn worker(ui: &mut egui::Ui, offer: &Offer, device: &str) -> Option<Command> {
    let (status, label, decision) = match offer.status {
        WorkerStatus::Unassigned => return None,
        WorkerStatus::Pending => (HELP_PENDING, ACCEPT_HELP, Decision::Accept),
        WorkerStatus::Active => (HELP_ACTIVE, PAUSE_HELP, Decision::Pause),
        WorkerStatus::Paused => (HELP_PAUSED, RESUME_HELP, Decision::Resume),
    };
    ui.strong(format!("{} · {status}", offer.server_name));
    ui.horizontal_wrapped(|ui| {
        let choice = if widgets::button(ui, label).clicked() {
            decision
        } else if widgets::button(ui, END_HELP).clicked() {
            Decision::Withdraw
        } else {
            return None;
        };
        Some(Command::Consent(Consent {
            server_id: offer.server_id.clone(),
            device_id: device.to_owned(),
            generation: offer.generation,
            revision: offer.revision,
            decision: choice,
        }))
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;
    use kiotalk_publication::registration::Keys;
    #[test]
    fn helping_always_requires_a_choice_on_this_pc() {
        let ctx = egui::Context::default();
        for (status, expected) in [
            (WorkerStatus::Pending, ACCEPT_HELP),
            (WorkerStatus::Active, PAUSE_HELP),
            (WorkerStatus::Paused, RESUME_HELP),
        ] {
            let offer = Offer {
                server_id: "s".into(),
                server_name: "Штаб".into(),
                generation: 2,
                revision: 1,
                status,
            };
            let drawn = ctx.run_ui(egui::RawInput::default(), |ui| {
                assert!(worker(ui, &offer, "pc").is_none());
            });
            for label in [expected, END_HELP] {
                assert!(
                    drawn
                        .shapes
                        .iter()
                        .any(|shape| matches!(&shape.shape,egui::Shape::Text(t) if t.galley.text()==label))
                );
            }
            drawn.drop_without_applying_deltas();
        }
    }

    #[test]
    fn pending_code_is_visible_only_on_the_new_computer_at_minimum_window_size() {
        let make = |status| {
            let keys = Keys::generate().public();
            Registered {
                device_id: keys.device_id(),
                status,
                version: 1,
                keys,
            }
        };
        let first = make(Status::Active);
        let second = make(Status::Pending);
        let expected = format!("{CODE}  {}", second.keys.code());
        for local in [&first, &second] {
            let view = View {
                local: local.keys.clone(),
                items: vec![first.clone(), second.clone()],
                meetings: true,
                agents: false,
                inputs: true,
                processing: true,
                queue: true,
                audio_grants: true,
                original_transfer: true,
                revision_retry: true,
                direct_transfer: false,
                recent: true,
                history: true,
                workers: true,
                offers: vec![],
            };
            let ctx = egui::Context::default();
            let mut panel = Panel::default();
            let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
            let mut labels = Vec::new();
            for _ in 0..3 {
                let output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(area),
                        ..Default::default()
                    },
                    |ui| {
                        assert!(panel.show(ui, Some(&view), false, None).is_none());
                    },
                );
                labels.clear();
                for shape in &output.shapes {
                    if let egui::Shape::Text(t) = &shape.shape {
                        if area.contains_rect(egui::Rect::from_min_size(t.pos, t.galley.size())) {
                            labels.push(t.galley.text().to_owned());
                        }
                    }
                }
                output.drop_without_applying_deltas();
            }
            assert!(labels.iter().any(|s| s == REFRESH));
            assert_eq!(labels.contains(&expected), local.status == Status::Pending);
            assert_eq!(labels.iter().any(|s| s == COMPARE), local.status == Status::Active);
        }
    }

    #[test]
    fn approval_requires_the_selected_device_code_and_fingerprint() {
        let keys = Keys::generate().public();
        let item = Registered {
            device_id: keys.device_id(),
            status: Status::Pending,
            version: 1,
            keys,
        };
        let mut panel = Panel {
            selected: Some(item.device_id.clone()),
            ..Panel::default()
        };
        assert!(panel.confirmed(&item).is_none());
        panel.code = item.keys.code();
        assert!(panel.confirmed(&item).is_none());
        panel.checked = true;
        assert!(
            matches!(panel.confirmed(&item),Some(Command::Approve{fingerprint,..}) if fingerprint == item.keys.fingerprint())
        );
        panel.selected = None;
        assert!(panel.confirmed(&item).is_none());
    }
}

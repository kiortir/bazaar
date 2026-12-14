//! Автор подтверждает участника, получатель отдельно выбирает скачивание.
use super::{Meeting, button};
use crate::api::devices::jobs::Step;
use kiotalk_publication::meeting::{AudioPermit, RetryMode};
#[cfg(test)]
mod tests;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Restoring,
    Access,
    Sharing,
    Retry,
}

pub enum Change {
    Restore,
    List,
    Find,
    Retry(u32, RetryMode),
    PermitSource(String, bool),
    Share(String),
    Allow(String),
    Revoke(String),
    Download(String),
    Cancel,
}

#[derive(Default)]
pub(crate) struct Panel {
    pub revision_retry: bool,
    pub operation: Option<Operation>,
    rerun: Option<u32>,
    pub direct: bool,
    pub allowed: Option<HashMap<String, AudioPermit>>,
    pub recipient: Option<String>,
    pub local: Option<std::path::PathBuf>,
    pub progress: Option<Step>,
    pub error: Option<&'static str>,
    confirm: Option<String>,
}

impl Panel {
    fn retry(&mut self, ui: &mut egui::Ui, meeting: &Meeting) -> Option<Change> {
        let visible = meeting.version.as_ref().map_or(0, |v| v.revision);
        if meeting.state == "failed" {
            self.rerun = None;
            ui.label("Не удалось проверить дорожки для распознавания. Проверьте файлы исходной записи.");
            if let Some(fence) = meeting.failed_fence
                && button(ui, "Возобновить обработку").clicked()
            {
                return Some(Change::Retry(visible.checked_add(1)?, RetryMode::Resume { fence }));
            }
        } else if meeting.state == "ready" && visible != 0 {
            if self.rerun == Some(visible) {
                ui.label(format!("Текст версии {visible} останется доступен до публикации нового. Поставить встречу в очередь ещё раз?"));
                if button(ui, "Подтвердить повторную обработку").clicked() {
                    self.rerun = None;
                    return Some(Change::Retry(visible, RetryMode::Rerun));
                }
                if button(ui, "Отмена").clicked() {
                    self.rerun = None;
                }
            } else if button(ui, "Распознать повторно…").clicked() {
                self.rerun = Some(visible);
            }
        } else {
            self.rerun = None;
        }
        None
    }

    fn download(&self, ui: &mut egui::Ui, meeting: &Meeting) -> Option<Change> {
        let permit = self
            .allowed
            .as_ref()
            .and_then(|list| list.get(self.recipient.as_ref()?));
        if let Some(path) = &self.local {
            ui.label("Оригинал WAV сохранён на этом компьютере.");
            if button(ui, "Скопировать путь к папке").clicked() {
                ui.ctx().copy_text(path.display().to_string());
            }
            if self.direct && matches!(meeting.state.as_str(), "waiting_source" | "queued") {
                if let Some(permission) = permit.and_then(|p| p.source_permission.as_ref()) {
                    ui.label("Автор разрешил передать звук для распознавания. Выбранный компьютер получит сжатые дорожки. При прямом соединении видны сетевые адреса. Закрытие карточки остановит передачу.");
                    if button(ui, "Стать источником на одну передачу").clicked() {
                        return Some(Change::Share(permission.clone()));
                    }
                } else if self.allowed.is_some() {
                    ui.label("Чтобы стать источником, нужно отдельное разрешение автора.");
                }
                return button(ui, "Проверить разрешение на передачу")
                    .clicked()
                    .then_some(Change::List);
            }
            return None;
        }
        if self.allowed.is_none() {
            return button(ui, "Проверить доступ к WAV").clicked().then_some(Change::List);
        }
        match permit {
            None => {
                ui.label("Чтобы скачать оригинал WAV, попросите автора открыть доступ.");
            }
            Some(item) if item.saved => {
                ui.label("Оригинал уже скачан. Для повторной загрузки попросите автора выдать новое разрешение.");
            }
            Some(_) if !self.direct => {
                ui.label("Прямая передача выключена.");
            }
            Some(item) => {
                ui.label(format!("Все дорожки WAV, {} байт. Скачать можно один раз. Автор должен быть в сети. При прямом соединении обе стороны видят сетевые адреса друг друга.",item.original.bytes));
                if button(ui, "Скачать оригинал WAV").clicked() {
                    return Some(Change::Download(item.grant_id.clone()));
                }
            }
        }
        button(ui, "Обновить доступ").clicked().then_some(Change::List)
    }

    pub(super) fn show(&mut self, ui: &mut egui::Ui, meeting: &Meeting) -> Option<Change> {
        if let Some(operation) = self.operation {
            if operation == Operation::Retry {
                ui.label("Ставим встречу в очередь…");
                return None;
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            match self.progress {
                _ if operation == Operation::Restoring => ui.label("Проверяем дорожки и сохраняем копию…"),
                Some(Step::Preparing) if operation == Operation::Sharing => {
                    ui.label("Сверяем оригинал и готовим дорожки для распознавания…")
                }
                Some(Step::Waiting) if operation == Operation::Sharing => {
                    ui.label("Ждём компьютер, который возьмёт встречу на распознавание…")
                }
                Some(Step::Sending) if operation == Operation::Sharing => {
                    ui.label("Передаём сжатые дорожки для распознавания…")
                }
                Some(Step::Waiting) => ui.label("Ожидаем прямого соединения с компьютером автора…"),
                Some(Step::Receiving { saved, total }) if saved < total => {
                    ui.label(format!("Получено {saved} из {total} байт WAV"))
                }
                Some(Step::Receiving { .. }) => ui.label("Проверяем и сохраняем оригинал WAV…"),
                _ => ui.label("Проверяем доступ к оригиналу…"),
            };
            return button(ui, "Отменить").clicked().then_some(Change::Cancel);
        }
        if let Some(error) = self.error {
            ui.label(error);
        }
        if meeting.state == "incomplete" {
            if self.revision_retry && self.recipient.is_none() {
                if meeting.restore_recording_id.is_none() {
                    ui.label("Откройте встречу на компьютере, где велась запись.");
                    return None;
                }
                ui.label("Восстановим запись в отдельной папке. Исходные файлы сохранятся. После проверки состава встречи участники получат текст. Распознавание может выполнить доверенный компьютер.");
                return button(ui, "Выбрать папку и восстановить для команды…")
                    .clicked()
                    .then_some(Change::Restore);
            }
            return None;
        }
        if self.recipient.is_some() {
            return self.download(ui, meeting);
        }
        if self.revision_retry
            && let Some(change) = self.retry(ui, meeting)
        {
            return Some(change);
        }
        self.author(ui, meeting)
    }

    fn author(&mut self, ui: &mut egui::Ui, meeting: &Meeting) -> Option<Change> {
        let Some(allowed) = &self.allowed else {
            return button(ui, "Доступ к оригиналу WAV").clicked().then_some(Change::List);
        };
        ui.strong("Доступ к оригиналу WAV");
        ui.label("Можно скачать все дорожки один раз. Сохранённую копию нельзя забрать обратно. При прямом соединении обе стороны видят сетевые адреса друг друга.");
        if !self.direct {
            ui.label("Прямая передача выключена. Можно отозвать ранее выданные разрешения.");
        }
        let mut result = None;
        if let Some(person) = meeting.participants.iter().find(|p| {
            p.account_id != meeting.author.account_id
                && self.confirm.as_ref() == Some(&p.account_id)
                && !allowed.contains_key(&p.account_id)
                && self.direct
        }) {
            ui.label(format!(
                "Разрешить скачать все дорожки участнику «{}» (ID {})?",
                person.name, person.account_id
            ));
            ui.horizontal_wrapped(|ui| {
                if button(ui, "Подтвердить выдачу").clicked() {
                    result = Some(Change::Allow(person.account_id.clone()));
                    self.confirm = None;
                }
                if button(ui, "Отмена").clicked() {
                    self.confirm = None;
                }
            });
        } else {
            self.confirm = None;
            let mut others = 0;
            for person in meeting
                .participants
                .iter()
                .filter(|p| p.account_id != meeting.author.account_id)
            {
                others += 1;
                let id = &person.account_id;
                ui.horizontal_wrapped(|ui| {
                    ui.label(format!("{} · ID {}", person.name, id));
                    if let Some(grant) = allowed.get(id) {
                        if grant.saved {
                            ui.label("Копия сохранена");
                            let enabled = grant.source_permission.is_some();
                            let label = if enabled {
                                "Отозвать право быть источником"
                            } else {
                                "Разрешить стать источником для распознавания"
                            };
                            if (self.direct || enabled) && button(ui, label).clicked() {
                                result = Some(Change::PermitSource(grant.grant_id.clone(), !enabled));
                            }
                        }
                        if button(ui, "Отозвать доступ").clicked() {
                            result = Some(Change::Revoke(id.clone()));
                        }
                    } else if self.direct && button(ui, "Разрешить скачивание…").clicked() {
                        self.confirm = Some(id.clone());
                    }
                });
            }
            if others == 0 {
                ui.label("Других участников нет.");
            }
            if button(ui, "Обновить разрешения").clicked() {
                result = Some(Change::List);
            }
            if button(ui, "Скрыть разрешения").clicked() {
                self.allowed = None;
            }
        }
        ui.separator();
        result
    }
}

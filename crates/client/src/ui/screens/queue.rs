//! Показ списка ничего не резервирует. До подтверждения видны размер и состав.
mod preferences;
#[cfg(test)]
mod tests;

use super::recognition::job_status;
use crate::{
    api::{
        ServerBrief,
        devices::jobs::{Step, queue::Outcome},
    },
    recognition::queue::{Access, Batch, Hold},
    ui::widgets::button,
};
use chrono::{DateTime, Local};
use kiotalk_core::settings::QueueSettings;
use kiotalk_publication::job::{Item, Status};
use std::collections::HashSet;

#[derive(Default, PartialEq, Eq, Copy, Clone)]
pub(crate) enum Tab {
    #[default]
    Available,
    Mine,
    Options,
}

pub(crate) enum Action {
    Close,
    Refresh,
    Save,
    Return,
    Install,
}

#[derive(Default)]
pub(crate) struct Panel {
    pub tab: Tab,
    pub options: QueueSettings,
    pub available: Vec<Item>,
    pub selected: HashSet<String>,
    pub batch: Batch,
    pub review: Option<Batch>,
    pub message: Option<&'static str>,
    pub installed: bool,
    pub hold: Option<Hold>,
    pub active: Option<Step>,
    pub current: Option<Item>,
    pub loading: bool,
}

fn amount(bytes: u64) -> String {
    format!("{} МиБ", bytes.div_ceil(1_048_576))
}

fn row(item: &Item, servers: &[ServerBrief]) -> String {
    let Some(d) = &item.details else { return String::new() };
    let when = DateTime::from_timestamp_millis(d.started_at_ms)
        .map(|v| v.with_timezone(&Local).format("%d.%m.%Y %H:%M").to_string())
        .unwrap_or_default();
    let team = servers
        .iter()
        .find(|s| s.id == item.server_id)
        .map_or("Сервер", |s| s.name.as_str());
    let title = match (&d.room, &d.author) {
        (Some(room), Some(author)) => format!("{room} · {author}"),
        _ => format!("№ {}", item.job_id.chars().take(12).collect::<String>()),
    };
    format!(
        "{team} · {title}\n{when} · {} мин · {}",
        d.duration_ms.div_ceil(60_000),
        amount(u64::try_from(item.bytes).unwrap_or_default())
    )
}

fn result(outcome: Outcome) -> String {
    match outcome {
        Outcome::Finished(step) => job_status(step),
        Outcome::Skipped(Status::Busy) => "Уже обрабатывает другой компьютер".into(),
        Outcome::Skipped(Status::WaitingSource) => "Компьютер с записью недоступен".into(),
        Outcome::Skipped(Status::WaitingDirect) => "Нет прямого соединения".into(),
        Outcome::Skipped(Status::Changed) => "Задание изменилось или уже выполнено".into(),
    }
}

impl Panel {
    fn available(&mut self, ui: &mut egui::Ui, servers: &[ServerBrief]) -> Option<Action> {
        if let Some(review) = &self.review {
            ui.strong(format!(
                "Записей к обработке — {} · {}",
                review.pending.len(),
                amount(review.bytes())
            ));
            ui.label("Берём по одной. Занятые записи пропустим. Новые записи в этот пакет не добавятся.");
            if review.pending.iter().any(|i| i.recording_id.is_empty()) {
                ui.label("При получении дорожек автор увидит сетевой адрес этого компьютера.");
            }
            for i in &review.pending {
                ui.label(row(i, servers));
            }
            if button(ui, "Начать обработку").clicked() {
                if let Some(mut plan) = self.review.take() {
                    plan.history = std::mem::take(&mut self.batch.history);
                    self.batch = plan;
                    self.tab = Tab::Mine;
                    self.selected.clear();
                }
            } else if button(ui, "Изменить выбор").clicked() {
                self.review = None;
            }
            return None;
        }
        if self.loading {
            ui.label("Получаем список записей…");
            return None;
        }
        if button(ui, "Обновить").clicked() {
            return Some(Action::Refresh);
        }
        if self.available.is_empty() {
            ui.label("Нет доступных записей. Для получения дорожек нужен компьютер автора.");
        }
        for item in &self.available {
            let mut selected = self.selected.contains(&item.job_id);
            if ui.checkbox(&mut selected, row(item, servers)).changed() {
                if selected {
                    self.selected.insert(item.job_id.clone());
                } else {
                    self.selected.remove(&item.job_id);
                }
            }
            ui.separator();
        }
        if !self.installed {
            return button(ui, "Установить модуль").clicked().then_some(Action::Install);
        }
        if !self.batch.pending.is_empty() || self.active.is_some() {
            ui.label("Сначала завершите текущую очередь.");
        } else if !self.available.is_empty() {
            let caption = if self.selected.len() == 1 {
                "Распознать на моём компьютере"
            } else {
                "Обработать выбранные"
            };
            if !self.selected.is_empty() && button(ui, caption).clicked() {
                self.review = Some(Batch::snapshot(&self.available, Some(&self.selected)));
            }
            if button(ui, "Обработать все доступные").clicked() {
                self.review = Some(Batch::snapshot(&self.available, None));
            }
        }
        None
    }

    fn mine(&mut self, ui: &mut egui::Ui, servers: &[ServerBrief]) -> Option<Action> {
        if let Some(reason) = self.hold {
            ui.strong(match reason {
                Hold::Manual => "Пауза",
                Hold::Call => "Пауза на время звонка",
                Hold::Activity => "Ждём простоя компьютера",
                Hold::Load => "Высокая нагрузка на компьютер",
                Hold::Schedule => "Ждём разрешённого времени",
            });
        }
        if let Some(step) = self.active {
            if let Some(item) = &self.current {
                ui.strong("Сейчас обрабатываем");
                ui.label(row(item, servers));
            }
            ui.label(job_status(step));
        }
        if self.batch.stopped {
            ui.label("После текущей записи новые задания не берём.");
        }
        let resume = self.batch.paused || self.batch.stopped;
        if button(ui, if resume { "Продолжить" } else { "Пауза" }).clicked() {
            self.batch.paused = !resume;
            self.batch.stopped = false;
        }
        if self.active.is_some() && button(ui, "Вернуть в общую очередь").clicked() {
            return Some(Action::Return);
        }
        if !self.batch.stopped && button(ui, "Завершить после текущей").clicked() {
            self.batch.stopped = true;
        }
        if self.batch.stopped
            && self.active.is_none()
            && !self.batch.pending.is_empty()
            && button(ui, "Убрать оставшиеся из списка").clicked()
        {
            self.batch.pending.clear();
        }
        ui.separator();
        let waiting = self
            .batch
            .pending
            .iter()
            .filter(|i| self.current.as_ref().is_none_or(|v| v.job_id != i.job_id));
        ui.strong(format!("Ожидают обработки — {}", waiting.clone().count()));
        for item in waiting {
            ui.label(row(item, servers));
        }
        if !self.batch.history.is_empty() {
            ui.separator();
            ui.strong("Итоги обработки");
            for (id, status) in self.batch.history.iter().rev() {
                ui.label(format!(
                    "№ {} · {}",
                    id.chars().take(12).collect::<String>(),
                    result(*status)
                ));
            }
        }
        None
    }

    pub fn show(&mut self, ui: &mut egui::Ui, servers: &[ServerBrief], access: Access) -> Option<Action> {
        let size = ui.ctx().content_rect().size();
        let modal = egui::Modal::new(egui::Id::unique("recognition-queue")).show(ui.ctx(), |ui| {
            ui.set_width((size.x - 56.0).clamp(240.0, 670.0));
            ui.set_height((size.y - 72.0).clamp(214.0, 610.0));
            let mut action = None;
            ui.horizontal_wrapped(|ui| {
                for (tab, title) in [
                    (Tab::Available, "Доступны для обработки"),
                    (Tab::Mine, "Моя очередь"),
                    (Tab::Options, "Автоматическая обработка"),
                ] {
                    if ui.selectable_value(&mut self.tab, tab, title).changed()
                        && tab == Tab::Available
                        && self.review.is_none()
                    {
                        action = Some(Action::Refresh);
                    }
                }
                if button(ui, "Закрыть").clicked() {
                    action = Some(Action::Close);
                }
            });
            ui.separator();
            if let Some(message) = self.message {
                ui.label(message);
            }
            egui::ScrollArea::vertical()
                .id_salt(("queue", self.tab as u8))
                .max_height(ui.available_height())
                .show(ui, |ui| {
                    action.or_else(|| match self.tab {
                        Tab::Available => self.available(ui, servers),
                        Tab::Mine => self.mine(ui, servers),
                        Tab::Options => preferences::edit(ui, &mut self.options, servers, access),
                    })
                })
                .inner
        });
        if modal.should_close() {
            Some(Action::Close)
        } else {
            modal.inner
        }
    }
}

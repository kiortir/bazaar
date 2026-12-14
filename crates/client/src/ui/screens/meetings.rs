//! «Мои встречи». Экран получает только проверенные данные текущего профиля.
pub(crate) mod access;
pub(crate) mod agents;
mod card;
pub mod preview;
#[cfg(test)]
mod tests;

use crate::ui::theme;
use crate::{api::devices::jobs::history::Snapshot, ui::widgets::button};
use chrono::{DateTime, Local};
use kiotalk_core::transcript::export::Format;
use kiotalk_publication::history::Meeting;
use std::collections::BTreeMap;

const EMPTY: &str = "Здесь появятся встречи, которые записали при вашем участии";
const NO_MATCH: &str = "Совпадений нет. Измените запрос или сбросьте фильтры.";
const PENDING: &str = "Нет ключа для этого компьютера";
const TITLE: &str = "Мои встречи";
const OFFLINE: &str = "Нет связи со службой";
const BACK: &str = "К списку";
const CLOSE: &str = "Закрыть";
const REFRESH: &str = "Обновить";

pub enum Action {
    Agents,
    Grants(access::Change),
    Play(usize),
    Stop,
    Queue,
    Close,
    Refresh,
    Open(String),
    Export(Format),
}

#[derive(Default)]
pub struct Browser {
    pub(crate) agents_enabled: bool,
    pub(crate) access: Option<access::Panel>,
    pub(crate) playback: Option<bool>,
    pub(crate) queue_enabled: bool,
    pub(crate) selected: Option<String>,
    filters: Filters,
    card: card::Card,
    pub(crate) message: Option<&'static str>,
}

#[derive(Default)]
struct Filters {
    extra: usize,
    query: String,
    server: String,
    day: String,
    state: String,
}

pub struct View<'a> {
    pub snapshot: &'a Snapshot,
    pub offline: bool,
    pub busy: bool,
    pub error: Option<&'static str>,
}

fn date(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms).map_or_else(
        || "—".into(),
        |d| d.with_timezone(&Local).format("%d.%m.%Y %H:%M").to_string(),
    )
}

fn duration(m: &Meeting) -> String {
    m.duration_ms.map_or_else(
        || "Запись не завершена".into(),
        |ms| {
            let s = ms / 1000;
            format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
        },
    )
}

fn status(m: &Meeting) -> &'static str {
    if m.version.as_ref().is_some_and(|v| !v.has_key) {
        return PENDING;
    }
    match m.state.as_str() {
        "recording" => "Идёт запись",
        "verifying" => "Проверяем состав встречи",
        "incomplete" => "Запись не завершена",
        "queued" => "Ожидает обработки",
        "waiting_source" => "Компьютер с записью недоступен",
        "assigned" => "Назначен исполнитель",
        "running" | "recognizing" => "Идёт распознавание",
        "paused" => "Обработка приостановлена",
        "publishing" => "Публикуем текст",
        "ready" => "Готово",
        "failed" => "Ошибка обработки",
        _ => "Состояние уточняется",
    }
}

fn summary(ui: &mut egui::Ui, m: &Meeting) {
    ui.label(
        egui::RichText::new(format!("{} · {}", m.room, m.server))
            .size(17.0)
            .strong(),
    );
    ui.colored_label(
        theme::TEXT_SECONDARY,
        format!(
            "{} · {} · Участников — {}",
            date(m.started_at_ms),
            duration(m),
            m.participants.len()
        ),
    );
    let performer = m.performer.as_ref().map_or("пока не назначен", |p| p.name.as_str());
    let label = if m.version.is_some() {
        "Распознал"
    } else {
        "Исполнитель"
    };
    ui.label(format!("Записал — {} · {label} — {performer}", m.author.name));
    let color = match status(m) {
        "Готово" => theme::GREEN,
        PENDING | "Ошибка обработки" | "Запись не завершена" => theme::RED_TEXT,
        _ => theme::BLUE_TEXT,
    };
    ui.colored_label(color, status(m));
}

fn dropdown(ui: &mut egui::Ui, label: &str, choice: &mut String, options: BTreeMap<&str, &str>) {
    let shown = options.get(choice.as_str()).copied().unwrap_or(label);
    if shown == label && !options.contains_key(choice.as_str()) {
        choice.clear();
    }
    egui::ComboBox::from_id_salt(label)
        .selected_text(shown)
        .width(175.0)
        .truncate()
        .show_ui(ui, |ui| {
            ui.selectable_value(choice, String::new(), label);
            for (key, name) in options {
                ui.selectable_value(choice, key.to_string(), name);
            }
        })
        .response
        .accessible_name(label);
}

impl Filters {
    fn matches(&self, m: &Meeting, data: &Snapshot, query: &str) -> bool {
        if (!self.server.is_empty() && self.server != m.server_id)
            || (!self.state.is_empty() && self.state != status(m))
            || (!self.day.trim().is_empty() && !date(m.started_at_ms).starts_with(self.day.trim()))
        {
            return false;
        }
        query.is_empty()
            || m.room.to_lowercase().contains(query)
            || m.server.to_lowercase().contains(query)
            || data.contains(&m.meeting_id, query)
    }

    fn list(&mut self, ui: &mut egui::Ui, data: &Snapshot) -> Option<Action> {
        if data.rows.is_empty() {
            ui.label(EMPTY);
            return None;
        }
        ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .hint_text("Поиск по названию и открытым расшифровкам")
                .desired_width(f32::INFINITY),
        )
        .accessible_name("Поиск по встречам");
        ui.horizontal_wrapped(|ui| {
            dropdown(
                ui,
                "Все серверы",
                &mut self.server,
                data.rows
                    .values()
                    .map(|m| (m.server_id.as_str(), m.server.as_str()))
                    .collect(),
            );
            dropdown(
                ui,
                "Все состояния",
                &mut self.state,
                data.rows.values().map(|m| (status(m), status(m))).collect(),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.day)
                    .hint_text("ДД.ММ.ГГГГ")
                    .desired_width(126.0),
            )
            .accessible_name("Дата встречи");
            if button(ui, "Сбросить").clicked() {
                *self = Self::default();
            }
        });
        let query = self.query.trim().to_lowercase();
        let mut rows = data
            .rows
            .values()
            .filter(|m| self.matches(m, data, &query))
            .collect::<Vec<_>>();
        rows.sort_by_key(|m| (std::cmp::Reverse(m.started_at_ms), &m.meeting_id));
        if rows.is_empty() {
            ui.label(NO_MATCH);
        }
        let limit = 50 + self.extra;
        let more = rows.len() > limit;
        for m in rows.into_iter().take(limit) {
            ui.separator();
            summary(ui, m);
            if button(ui, "Открыть").clicked() {
                return Some(Action::Open(m.meeting_id.clone()));
            }
        }
        if more && button(ui, "Показать ещё встречи").clicked() {
            self.extra += 50;
        }
        None
    }
}

impl Browser {
    pub fn open(&mut self, id: Option<String>) {
        self.access = None;
        self.card = card::Card::default();
        self.message = None;
        self.selected = id;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, view: &View<'_>) -> Option<Action> {
        let size = ui.ctx().content_rect().size();
        let modal = egui::Modal::new(egui::Id::unique("my-meetings")).show(ui.ctx(), |ui| {
            ui.set_width((size.x - 56.0).clamp(240.0, 680.0));
            ui.set_height((size.y - 72.0).clamp(214.0, 620.0));
            let mut action = None;
            ui.horizontal_wrapped(|ui| {
                ui.heading(TITLE);
                if self.agents_enabled && self.selected.is_none() && button(ui, "Доступ для агентов").clicked()
                {
                    action = Some(Action::Agents);
                }
                if self.queue_enabled && self.selected.is_none() && button(ui, "Обработка записей").clicked()
                {
                    action = Some(Action::Queue);
                }
                if self.selected.is_some() && button(ui, BACK).clicked() {
                    self.open(None);
                    action = Some(Action::Stop);
                }
                if self.playback == Some(true) && button(ui, "Остановить звук").clicked() {
                    action = Some(Action::Stop);
                }
                if !view.busy && button(ui, REFRESH).clicked() {
                    action = Some(Action::Refresh);
                }
                if button(ui, CLOSE).clicked() {
                    action = Some(Action::Close);
                }
            });
            ui.separator();
            let data = view.snapshot;
            egui::ScrollArea::vertical()
                .id_salt(("history", &self.selected))
                .max_height(ui.available_height())
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    if let Some(error) = view.error {
                        ui.label(error);
                    }
                    if view.offline {
                        if data.synced_ms > 0 {
                            ui.label(format!("{OFFLINE}. Данные на {}", date(data.synced_ms)));
                        } else {
                            ui.label(OFFLINE);
                        }
                    }
                    if let Some(msg) = self.message {
                        ui.label(msg);
                    }
                    if data.synced_ms == 0 {
                        if view.busy {
                            ui.label("Получаем встречи…");
                        }
                        return;
                    }
                    if let Some(id) = self.selected.as_ref() {
                        if let Some(m) = data.rows.get(id) {
                            if let Some(p) = &mut self.access {
                                action = action.take().or_else(|| p.show(ui, m).map(Action::Grants));
                            }
                            action = action
                                .take()
                                .or_else(|| self.card.show(ui, m, data.text(id), view, self.playback == Some(false)));
                        } else {
                            ui.label("Встреча больше недоступна. Вернитесь к списку.");
                        }
                    } else {
                        action = action.take().or_else(|| self.filters.list(ui, data));
                    }
                });
            action
        });
        if modal.should_close() {
            Some(Action::Close)
        } else {
            modal.inner
        }
    }
}

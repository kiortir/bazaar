//! Выдача прав действует до указанного срока или выхода из текущего профиля.
use super::{Snapshot, button, date};
use crate::meetings::agents::{Access, Issued, Rights, Scope};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

#[derive(Default)]
pub(crate) struct Panel {
    name: String,
    servers: BTreeSet<String>,
    rights: Rights,
    duration: usize,
    pub issued: Option<Issued>,
    pub error: Option<&'static str>,
}

pub(crate) enum Action {
    Connect,
    Issue(Scope),
    Revoke(String),
    Close,
}

fn access(ui: &mut egui::Ui, item: &Access, teams: &BTreeMap<&str, &str>) -> Option<Action> {
    let scope = &item.scope;
    ui.strong(&scope.name);
    for id in &scope.servers {
        let team = teams.get(id.as_str()).copied().unwrap_or("Сервер недоступен");
        ui.label(format!("{team} · {id}"));
    }
    let rights = scope.rights;
    let operations = [
        (rights.list, "Список встреч"),
        (rights.read, "Чтение"),
        (rights.search, "Поиск"),
        (rights.export, "Экспорт"),
    ];
    ui.label(
        operations
            .into_iter()
            .filter_map(|(enabled, name)| enabled.then_some(name))
            .collect::<Vec<_>>()
            .join(" · "),
    );
    let left = item
        .until
        .saturating_duration_since(Instant::now())
        .as_secs()
        .div_ceil(60);
    let last = item.last_call.map_or_else(|| "ещё не было".to_owned(), date);
    ui.label(format!("Осталось {left} мин. Последнее обращение — {last}"));
    ui.push_id(&item.id, |ui| {
        button(ui, "Отозвать доступ")
            .clicked()
            .then(|| Action::Revoke(item.id.clone()))
    })
    .inner
}

impl Panel {
    fn form(&mut self, ui: &mut egui::Ui, teams: &BTreeMap<&str, &str>, verified: bool) -> Option<Action> {
        ui.strong("Новый доступ");
        ui.label("Агент сможет читать данные с этого компьютера до истечения срока или выхода из профиля. Он может сохранить полученные тексты. Аудио и управление обработкой недоступны.");
        ui.add(
            egui::TextEdit::singleline(&mut self.name)
                .char_limit(64)
                .hint_text("Название агента"),
        )
        .accessible_name("Название агента");
        ui.label("Серверы");
        self.servers.retain(|id| teams.contains_key(id.as_str()));
        for (&id, &name) in teams {
            let mut selected = self.servers.contains(id);
            if ui.checkbox(&mut selected, format!("{name} · {id}")).changed() {
                if selected {
                    self.servers.insert(id.into());
                } else {
                    self.servers.remove(id);
                }
            }
        }
        if teams.is_empty() {
            ui.label("Нет серверов с доступными встречами.");
        }
        ui.label("Разрешённые действия");
        ui.checkbox(&mut self.rights.list, "Список встреч и участников");
        ui.checkbox(&mut self.rights.read, "Чтение расшифровок");
        ui.checkbox(
            &mut self.rights.search,
            "Поиск с фрагментами из открытых на этом компьютере текстов",
        );
        self.rights.export &= self.rights.read;
        ui.add_enabled(
            self.rights.read,
            egui::Checkbox::new(&mut self.rights.export, "Экспорт текста"),
        );
        let times = [("15 минут", 900), ("1 час", 3600), ("8 часов", 28800), ("Сутки", 86400)];
        ui.horizontal_wrapped(|ui| {
            ui.label("Срок");
            for (i, (name, _)) in times.iter().enumerate() {
                ui.selectable_value(&mut self.duration, i, *name);
            }
        });
        if !verified {
            ui.label("Для выдачи доступа нужна связь со службой.");
        }
        let valid = verified
            && !self.name.trim().is_empty()
            && !self.servers.is_empty()
            && (self.rights.list || self.rights.read || self.rights.search);
        if ui
            .add_enabled(valid, egui::Button::new("Разрешить выбранные действия"))
            .clicked()
        {
            return Some(Action::Issue(Scope {
                name: self.name.trim().into(),
                rights: self.rights,
                servers: self.servers.clone(),
                lifetime: Duration::from_secs(times[self.duration].1),
            }));
        }
        None
    }

    fn reveal(&mut self, ui: &mut egui::Ui) -> Option<Action> {
        let issued = self.issued.as_ref()?;
        ui.strong("Доступ выдан");
        ui.label("Для MCP скопируйте настройки запуска. Секрет хранится в защищённом виде в вашем профиле Windows и не попадает в команду.");
        if button(ui, "Скопировать настройки MCP").clicked() {
            return Some(Action::Connect);
        }
        ui.label(format!("Адрес для подключения — http://{}/v1", issued.address));
        ui.label(
            "Для прямого подключения по HTTP скопируйте секрет сейчас. После закрытия окна получить его снова нельзя.",
        );
        if button(ui, "Скопировать секрет").clicked() {
            ui.ctx().copy_text(issued.secret.to_string());
        }
        if button(ui, "Готово").clicked() {
            *self = Self::default();
        }
        None
    }

    pub fn show(&mut self, ui: &mut egui::Ui, data: &Snapshot, active: &[Access], verified: bool) -> Option<Action> {
        let teams = data
            .rows
            .values()
            .map(|m| (m.server_id.as_str(), m.server.as_str()))
            .collect::<BTreeMap<_, _>>();
        let size = ui.ctx().content_rect().size();
        let modal = egui::Modal::new(egui::Id::unique("meeting-agents")).show(ui.ctx(), |ui| {
            ui.set_width((size.x - 64.0).clamp(230.0, 540.0));
            ui.set_height((size.y - 72.0).clamp(214.0, 620.0));
            ui.heading("Доступ для агентов");
            if button(ui, "Назад к встречам").clicked() {
                return Some(Action::Close);
            }
            egui::ScrollArea::vertical()
                .max_height(ui.available_height())
                .show(ui, |ui| {
                    if active.is_empty() {
                        ui.label("Доступ выключен.");
                    }
                    for grant in active {
                        ui.separator();
                        if let Some(action) = access(ui, grant, &teams) {
                            return Some(action);
                        }
                    }
                    ui.separator();
                    if let Some(error) = self.error {
                        ui.label(error);
                    }
                    if self.issued.is_some() {
                        self.reveal(ui)
                    } else {
                        self.form(ui, &teams, verified)
                    }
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

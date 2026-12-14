//! Подтверждение разовой передачи. Источник не требует установленной модели.
use super::{Command, Panel, job_status, widgets};

pub(super) const TITLE: &str = "Передача между компьютерами";
const TAKE: &str = "Взять одну запись для распознавания";
const OFFER: &str = "Предложить выбранную запись";
const WARNING: &str = "Участник встречи или назначенный помощник получит аудиодорожки и сможет сохранить звук и текст. При прямом соединении компьютеры видят сетевые адреса друг друга.";

pub(crate) enum Job {
    Local,
    Offer { server: String, recording: String },
    Take { server: String },
}

pub(crate) struct Source {
    pub server: String,
    pub recording: String,
    pub label: String,
}

#[derive(Default)]
pub(crate) struct Direct {
    pub sources: Option<Vec<Source>>,
    pub failed: bool,
    pub(super) server: String,
    pub(super) recording: String,
}

impl Panel {
    pub(super) fn show_direct(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        let panel = self.direct.as_mut()?;
        ui.strong(TITLE);
        if let Some(step) = self.work {
            ui.label(job_status(step));
        }
        let command = egui::ScrollArea::vertical()
            .max_height(332.0)
            .show(ui, |ui| {
                ui.label("Выберите сервер");
                for item in &self.servers {
                    if ui.radio_value(&mut panel.server, item.id.clone(), &item.name).changed() {
                        panel.recording.clear();
                    }
                }
                if !self.servers.iter().any(|s| s.id == panel.server) {
                    return None;
                }
                ui.separator();
                if self.view.as_ref().is_some_and(|v| v.current.is_some() && !v.blocked) {
                    ui.small("При прямом соединении автор увидит сетевой адрес этого компьютера.");
                    if widgets::button(ui, TAKE).clicked() {
                        return Some(Command::Process(Job::Take {
                            server: panel.server.clone(),
                        }));
                    }
                    ui.separator();
                }
                ui.strong("Передать свою запись");
                if panel.failed {
                    ui.label("Не удалось прочитать список записей.");
                    return None;
                }
                let Some(items) = &panel.sources else {
                    ui.label("Проверяем доступные записи…");
                    return None;
                };
                let mut available = false;
                for source in items.iter().filter(|s| s.server == panel.server) {
                    ui.radio_value(&mut panel.recording, source.recording.clone(), &source.label);
                    available = true;
                }
                if !available {
                    ui.label("На этом сервере нет подготовленных записей для передачи.");
                    return None;
                }
                ui.small(WARNING);
                if !panel.recording.is_empty() && widgets::button(ui, OFFER).clicked() {
                    return Some(Command::Process(Job::Offer {
                        server: panel.server.clone(),
                        recording: panel.recording.clone(),
                    }));
                }
                None
            })
            .inner;
        ui.separator();
        if widgets::button(ui, super::BACK).clicked() {
            self.direct = None;
            self.work = None;
        }
        command
    }
}

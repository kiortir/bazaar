//! Локальная запись не попадает в список встреч и не открывает сетевых команд.
use super::{Command, Progress, Step, job_status, widgets};
use kiotalk_core::recording::local::{Import, Kind};
use std::path::PathBuf;

pub(crate) const APPROXIMATE: &str = "Старая запись. Время реплик приблизительное.";
#[derive(Clone, Copy)]
pub(crate) enum Action {
    Pick,
    Restore,
    Recognize,
    Save,
    Back,
}

pub(crate) enum State {
    Checking,
    Restoring,
    Recognizing(Progress),
    Preview {
        recording: Box<Import>,
        restored: Option<PathBuf>,
    },
    Failed(&'static str),
    Ready {
        text: String,
        message: Option<&'static str>,
    },
}

impl State {
    pub(crate) fn busy(&self) -> bool {
        matches!(self, Self::Checking | Self::Restoring | Self::Recognizing(_))
    }
    pub(super) fn show(&self, ui: &mut egui::Ui) -> Option<Command> {
        ui.strong("Запись на этом компьютере");
        ui.label("Звук и текст остаются на компьютере. Встреча не публикуется в команде.");
        match self {
            Self::Checking => {
                ui.label("Проверяем файлы записи…");
            }
            Self::Restoring => {
                ui.label("Копируем дорожки и проверяем длительность…");
            }
            Self::Recognizing(p) => {
                ui.label(job_status(Step::Running(*p)));
            }
            Self::Failed(message) => {
                ui.label(*message);
            }
            Self::Preview { recording, restored } => {
                let m = recording.manifest();
                ui.label(format!(
                    "{} · Дорожек — {} · {} с",
                    m.room,
                    m.participants.len(),
                    m.duration_ms.div_ceil(1000)
                ));
                if let Some(path) = restored {
                    ui.label(format!("Копия сохранена в {}", path.display()));
                }
                if recording.kind() == Kind::Incomplete {
                    ui.label("Запись не завершена. Проверьте, что запись остановлена, а папка выбрана верно. Восстановим доступный звук в новой папке. Исходные файлы сохранятся.");
                    if widgets::button(ui, "Выбрать место и восстановить копию…").clicked()
                    {
                        return Some(Command::Local(Action::Restore));
                    }
                } else {
                    if recording.kind() == Kind::Legacy {
                        ui.label(APPROXIMATE);
                    }
                    if widgets::button(ui, "Распознать только локально").clicked() {
                        return Some(Command::Local(Action::Recognize));
                    }
                }
            }
            Self::Ready { text, message } => {
                egui::ScrollArea::vertical()
                    .max_height((ui.ctx().content_rect().height() - 270.0).clamp(64.0, 235.0))
                    .show(ui, |ui| {
                        ui.label(text);
                    });
                if let Some(message) = message {
                    ui.label(*message);
                }
                if widgets::button(ui, "Скопировать текст").clicked() {
                    ui.ctx().copy_text(text.clone());
                }
                if widgets::button(ui, "Сохранить TXT…").clicked() {
                    return Some(Command::Local(Action::Save));
                }
                ui.small("При закрытии несохранённый текст будет потерян.");
            }
        }
        if self.busy() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            widgets::button(ui, "Отменить").clicked().then_some(Command::Cancel)
        } else {
            widgets::button(ui, "Назад")
                .clicked()
                .then_some(Command::Local(Action::Back))
        }
    }
}

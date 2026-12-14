//! Последние опубликованные версии текущего профиля. В окне только один
//! расшифрованный текст. Возврат к списку заново проверяет права.

use super::{BACK, Command, widgets};
use kiotalk_core::transcript::{Segment, Transcript};
use kiotalk_publication::Recent;

pub(super) const TITLE: &str = "Последние расшифровки";
const PENDING: &str = "Для этого компьютера пока нет ключа";
const FAILED: &str = "Не удалось получить расшифровки. Проверьте соединение и доступ к встрече.";
const EMPTY: &str = "Пока нет опубликованных расшифровок.";
const SILENCE: &str = "В записи не обнаружена речь.";
const COPY: &str = "Копировать текст";
const OPEN: &str = "Открыть";
const LOADING: &str = "Получаем данные…";
const CLOSE: &str = "Закрыть";

pub(crate) enum History {
    Off,
    Idle,
    Loading,
    Failed,
    List(Vec<Recent>),
    Text(Box<Transcript>),
}

fn line(s: &Segment) -> String {
    let seconds = s.start_ms / 1000;
    format!(
        "{:02}:{:02}:{:02}  {} — {}",
        seconds / 3600,
        (seconds / 60) % 60,
        seconds % 60,
        s.name,
        s.text
    )
}

impl History {
    pub(super) fn open(&self) -> bool {
        !matches!(self, Self::Off | Self::Idle)
    }
    pub(super) fn show(&mut self, ui: &mut egui::Ui) -> Option<Command> {
        ui.strong(TITLE);
        let mut cmd = None;
        egui::ScrollArea::vertical()
            .id_salt("recent-transcripts")
            .max_height(320.0)
            .show(ui, |ui| match self {
                Self::List(items) => {
                    if items.is_empty() {
                        ui.label(EMPTY);
                    }
                    for item in items {
                        ui.separator();
                        ui.label(format!("{} · {} · {} UTC", item.server, item.room, item.started_utc));
                        if !item.has_key {
                            ui.small(PENDING);
                        } else if widgets::button(ui, OPEN).clicked() {
                            cmd = Some(Command::Browse(Some(item.clone())));
                        }
                    }
                }
                Self::Text(text) => {
                    if text.segments.is_empty() {
                        ui.label(SILENCE);
                    }
                    for segment in &text.segments {
                        ui.label(line(segment));
                    }
                }
                Self::Failed => {
                    ui.label(FAILED);
                }
                Self::Loading => {
                    ui.label(LOADING);
                }
                Self::Idle | Self::Off => (),
            });
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            if matches!(self, Self::Loading) {
                if widgets::button(ui, CLOSE).clicked() {
                    cmd = Some(Command::Close);
                }
                return;
            }
            if widgets::button(ui, BACK).clicked() {
                if matches!(self, Self::Text(_)) {
                    cmd = Some(Command::Browse(None));
                } else {
                    *self = Self::Idle;
                }
            }
            if let Self::Text(text) = self
                && !text.segments.is_empty()
                && widgets::button(ui, COPY).clicked()
            {
                ui.ctx()
                    .copy_text(text.segments.iter().map(line).collect::<Vec<_>>().join("\n"));
            }
        });
        cmd
    }
}

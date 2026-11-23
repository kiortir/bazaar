use kiotalk_core::APP_NAME;
use tokio::sync::mpsc;

use crate::session::{self, UiEvent};

enum Screen {
    Start { name: String, link: String, error: String },
    Connecting,
    InRoom { room: String, connection: String, participants: Vec<ParticipantRow> },
}

#[derive(Clone)]
struct ParticipantRow {
    identity: String,
    name: String,
    frames: u64,
}

#[derive(Clone, Copy)]
enum Action {
    JoinByLink,
}

pub struct App {
    rt: tokio::runtime::Runtime,
    tx: mpsc::UnboundedSender<UiEvent>,
    rx: mpsc::UnboundedReceiver<UiEvent>,
    screen: Screen,
}

impl App {
    pub fn new() -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("не удалось запустить tokio");
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rt,
            tx,
            rx,
            screen: Screen::Start { name: String::new(), link: String::new(), error: String::new() },
        }
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::JoinByLink => {
                let Screen::Start { name, link, .. } = &self.screen else {
                    return;
                };
                let (name, link) = (name.trim().to_string(), link.trim().to_string());
                let error = if name.is_empty() {
                    Some("Введите имя")
                } else if link.is_empty() {
                    Some("Вставьте ссылку на встречу")
                } else {
                    None
                };
                match error {
                    Some(error) => {
                        self.screen = Screen::Start { name, link, error: error.to_string() };
                    }
                    None => {
                        self.screen = Screen::Connecting;
                        session::spawn_by_link(link, name, self.tx.clone(), self.rt.handle());
                    }
                }
            }
        }
    }

    fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Connected { room } => {
                self.screen =
                    Screen::InRoom { room, connection: session::CONNECTION_CONNECTED.to_string(), participants: Vec::new() };
            }
            UiEvent::ConnectionChanged(state) => {
                if let Screen::InRoom { connection, .. } = &mut self.screen {
                    *connection = state;
                }
            }
            UiEvent::ParticipantJoined { identity, name } => {
                if let Screen::InRoom { participants, .. } = &mut self.screen {
                    participants.push(ParticipantRow { identity, name, frames: 0 });
                }
            }
            UiEvent::ParticipantLeft { identity } => {
                if let Screen::InRoom { participants, .. } = &mut self.screen {
                    participants.retain(|row| row.identity != identity);
                }
            }
            UiEvent::Frames { identity, count } => {
                if let Screen::InRoom { participants, .. } = &mut self.screen {
                    if let Some(row) = participants.iter_mut().find(|row| row.identity == identity) {
                        row.frames = count;
                    }
                }
            }
            UiEvent::Failed(error) => {
                self.screen = Screen::Start { name: String::new(), link: String::new(), error };
            }
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(event) = self.rx.try_recv() {
            self.apply_event(event);
        }

        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut action = None;
        egui::CentralPanel::default().show(ui, |ui| match &mut self.screen {
            Screen::Start { name, link, error } => {
                ui.heading(APP_NAME);
                ui.horizontal(|ui| {
                    ui.label("Имя");
                    ui.text_edit_singleline(name);
                });
                ui.horizontal(|ui| {
                    ui.label("Ссылка");
                    ui.text_edit_singleline(link);
                });
                if !error.is_empty() {
                    ui.colored_label(egui::Color32::RED, error.as_str());
                }
                if ui.button("Войти").clicked() {
                    action = Some(Action::JoinByLink);
                }
            }
            Screen::Connecting => {
                ui.label("Подключение…");
            }
            Screen::InRoom { room, connection, participants } => {
                ui.heading(room);
                ui.label(format!("Состояние: {connection}"));
                ui.separator();
                egui::Grid::new("participants").striped(true).show(ui, |ui| {
                    ui.label("Участник");
                    ui.label("Кадры");
                    ui.end_row();
                    for row in participants {
                        ui.label(&row.name);
                        ui.label(row.frames.to_string());
                        ui.end_row();
                    }
                });
            }
        });
        if let Some(action) = action {
            self.apply(action);
        }
    }
}

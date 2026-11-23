use std::env;

use kiotalk_core::APP_NAME;
use tokio::sync::mpsc;

use crate::session::{self, JoinParams, UiEvent};

enum Screen {
    Start { error: String },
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
    JoinFromEnv,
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
        Self { rt, tx, rx, screen: Screen::Start { error: String::new() } }
    }

    fn apply(&mut self, action: Action) {
        match action {
            Action::JoinFromEnv => match join_params_from_env() {
                Ok(params) => {
                    self.screen = Screen::Connecting;
                    session::spawn(params, self.tx.clone(), self.rt.handle());
                }
                Err(error) => self.screen = Screen::Start { error },
            },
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
            UiEvent::Failed(error) => self.screen = Screen::Start { error },
        }
    }
}

fn join_params_from_env() -> Result<JoinParams, String> {
    let read =
        |name: &str| env::var(name).map_err(|_| format!("Не задана переменная окружения {name}"));
    Ok(JoinParams {
        url: read("KIOTALK_URL")?,
        token: read("KIOTALK_TOKEN")?,
        key: read("KIOTALK_KEY")?.into_bytes(),
    })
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
            Screen::Start { error } => {
                ui.heading(APP_NAME);
                if !error.is_empty() {
                    ui.colored_label(egui::Color32::RED, error.as_str());
                }
                if ui.button("Войти по переменным окружения").clicked() {
                    action = Some(Action::JoinFromEnv);
                }
                ui.label("Нужны KIOTALK_URL, KIOTALK_TOKEN, KIOTALK_KEY");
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

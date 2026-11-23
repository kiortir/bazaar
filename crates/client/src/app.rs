use kiotalk_core::APP_NAME;
use tokio::sync::mpsc;

use crate::room_screen::{self, RoomAction, RoomState};
use crate::session::{self, Device, ParticipantRow, SessionCommand, UiEvent};

enum Screen {
    Start { name: String, link: String, error: String },
    Connecting,
    InRoom(RoomView),
}

/// Состояние окна встречи.
struct RoomView {
    room: String,
    connection: String,
    participants: Vec<ParticipantRow>,
    microphones: Vec<Device>,
    outputs: Vec<Device>,
    /// Идентификаторы выбранных устройств; `None` — системное устройство по умолчанию.
    microphone: Option<String>,
    output: Option<String>,
    notice: Option<String>,
}

impl RoomView {
    fn new(room: String) -> Self {
        Self {
            room,
            connection: session::CONNECTION_CONNECTED.to_string(),
            participants: Vec::new(),
            microphones: Vec::new(),
            outputs: Vec::new(),
            microphone: None,
            output: None,
            notice: None,
        }
    }
}

pub struct App {
    rt: tokio::runtime::Runtime,
    tx: mpsc::UnboundedSender<UiEvent>,
    rx: mpsc::UnboundedReceiver<UiEvent>,
    /// Канал команд текущей сессии; `None`, пока встречи нет.
    commands: Option<mpsc::UnboundedSender<SessionCommand>>,
    /// Имя и ссылка последнего входа: с ними окно возвращается на стартовый экран.
    name: String,
    link: String,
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
            commands: None,
            name: String::new(),
            link: String::new(),
            screen: Screen::Start { name: String::new(), link: String::new(), error: String::new() },
        }
    }

    fn pump_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.apply_event(event);
        }
    }

    fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Connected { room } => self.screen = Screen::InRoom(RoomView::new(room)),
            UiEvent::ConnectionChanged(state) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.connection = state;
                }
            }
            UiEvent::Participants(rows) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.participants = rows;
                }
            }
            UiEvent::Devices { microphones, outputs, microphone, output } => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.microphones = microphones;
                    view.outputs = outputs;
                    view.microphone = microphone;
                    view.output = output;
                }
            }
            UiEvent::Notice(text) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.notice = Some(text);
                }
            }
            UiEvent::Left { notice } | UiEvent::Failed { text: notice, .. } => {
                self.commands = None;
                self.screen = Screen::Start { name: self.name.clone(), link: self.link.clone(), error: notice };
            }
        }
    }

    fn join(&mut self) {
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
            Some(error) => self.screen = Screen::Start { name, link, error: error.to_string() },
            None => {
                let (commands, receiver) = mpsc::unbounded_channel();
                self.commands = Some(commands);
                self.name = name.clone();
                self.link = link.clone();
                session::spawn_by_link(link, name, self.tx.clone(), receiver, self.rt.handle());
                self.screen = Screen::Connecting;
            }
        }
    }

    fn apply_room(&mut self, ctx: &egui::Context, action: RoomAction) {
        let command = match action {
            RoomAction::CopyLink => {
                ctx.copy_text(self.link.clone());
                return;
            }
            RoomAction::ToggleMicrophone => {
                let on = match &self.screen {
                    Screen::InRoom(view) => !view.participants.iter().any(|row| row.is_self && row.microphone_on),
                    _ => false,
                };
                SessionCommand::SetMicrophone(on)
            }
            RoomAction::SelectMicrophone(id) => SessionCommand::SelectMicrophone(id),
            RoomAction::SelectOutput(id) => SessionCommand::SelectOutput(id),
            RoomAction::Leave => SessionCommand::Leave,
            RoomAction::HideNotice => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.notice = None;
                }
                return;
            }
        };
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut join = false;
        let mut room_actions = Vec::new();
        match &mut self.screen {
            Screen::Start { name, link, error } => {
                egui::CentralPanel::default().show(ui, |ui| {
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
                        join = true;
                    }
                });
            }
            Screen::Connecting => {
                egui::CentralPanel::default().show(ui, |ui| ui.label("Подключение…"));
            }
            Screen::InRoom(view) => {
                room_actions = room_screen::show(
                    ui,
                    RoomState {
                        room: &view.room,
                        connection: &view.connection,
                        participants: &view.participants,
                        microphones: &view.microphones,
                        outputs: &view.outputs,
                        microphone: view.microphone.as_deref(),
                        output: view.output.as_deref(),
                        notice: view.notice.as_deref(),
                    },
                );
            }
        }
        if join {
            self.join();
        }
        for action in room_actions {
            self.apply_room(ui.ctx(), action);
        }
    }
}

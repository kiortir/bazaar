use std::path::PathBuf;

use kiotalk_core::{APP_NAME, invite::service_base, settings::Settings};
use tokio::sync::mpsc;

use crate::api::{ApiError, CreatedRoom};
use crate::room_screen::{self, RoomAction, RoomState};
use crate::session::{self, Device, ParticipantRow, SessionCommand, UiEvent};
use crate::start_screen::{
    self, SettingsAction, StartAction, StartError, StartForm, validate_join_form,
};

/// Результат запроса «Создать встречу»: из фоновой задачи в окно.
type CreateResult = Result<CreatedRoom, ApiError>;

enum Screen {
    Start(StartForm),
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
    create_tx: mpsc::UnboundedSender<CreateResult>,
    create_rx: mpsc::UnboundedReceiver<CreateResult>,
    /// Канал команд текущей сессии; `None`, пока встречи нет.
    commands: Option<mpsc::UnboundedSender<SessionCommand>>,
    settings: Settings,
    settings_path: PathBuf,
    settings_open: bool,
    /// Почему открыты настройки: подсказка вверху окна.
    settings_hint: Option<&'static str>,
    settings_error: Option<String>,
    /// Редактируемая копия настроек: применяется кнопкой «Сохранить».
    draft: Settings,
    /// Ссылка, по которой вошли: её копирует «Пригласить» во встрече.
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
        let (create_tx, create_rx) = mpsc::unbounded_channel();

        let settings_path = settings_path();
        // Файла нет — первый запуск: сразу просим секрет организатора.
        let first_run = !settings_path.exists();
        let (settings, settings_error) = match Settings::load(&settings_path) {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error.to_string())),
        };
        // Копии снимаются до того, как `settings` уйдёт в структуру.
        let draft = settings.clone();
        let name = settings.name.clone();
        Self {
            rt,
            tx,
            rx,
            create_tx,
            create_rx,
            commands: None,
            settings,
            settings_path,
            settings_open: first_run || settings_error.is_some(),
            settings_hint: first_run.then_some(start_screen::HINT_FIRST_RUN),
            settings_error,
            draft,
            link: String::new(),
            screen: Screen::Start(StartForm::new(&name)),
        }
    }

    fn pump_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.apply_event(event);
        }
        while let Ok(result) = self.create_rx.try_recv() {
            self.apply_created(result);
        }
    }

    fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Connected { room } => {
                // Адрес сервера подставляется из первой ссылки, по которой вошли, если его ещё не задали.
                if self.settings.server_url.is_empty() {
                    if let Some(base) = service_base(&self.link) {
                        self.settings.server_url = base;
                        self.save_settings();
                    }
                }
                self.screen = Screen::InRoom(RoomView::new(room));
            }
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
            UiEvent::Left { notice } => self.back_to_start(notice, false),
            UiEvent::Failed { text, retryable } => self.back_to_start(text, retryable),
        }
    }

    fn apply_created(&mut self, result: CreateResult) {
        if let Screen::Start(form) = &mut self.screen {
            form.busy = false;
        }
        match result {
            Ok(created) => {
                if let Screen::Start(form) = &mut self.screen {
                    self.link = created.url.clone();
                    form.link = created.url;
                    form.created_until = Some(created.expires_at);
                    form.error = None;
                }
            }
            Err(error) => {
                if let Screen::Start(form) = &mut self.screen {
                    form.error = Some(StartError { text: error.text(), retryable: error.retryable() });
                }
                // Неверный секрет: сразу открываем поле, где его поправить.
                if error == ApiError::BadOrganizerSecret {
                    self.open_settings(Some(start_screen::HINT_BAD_SECRET));
                }
            }
        }
    }

    /// Возвращает на стартовый экран, сохраняя имя и ссылку.
    fn back_to_start(&mut self, text: String, retryable: bool) {
        self.commands = None;
        self.screen = Screen::Start(StartForm {
            name: self.settings.name.clone(),
            link: self.link.clone(),
            error: (!text.is_empty()).then(|| StartError { text, retryable }),
            created_until: None,
            busy: false,
        });
    }

    fn join(&mut self) {
        let Screen::Start(form) = &self.screen else {
            return;
        };
        if form.busy {
            return;
        }
        let form = match validate_join_form(&form.name, &form.link) {
            Ok(form) => form,
            Err(text) => {
                if let Screen::Start(form) = &mut self.screen {
                    form.error = Some(StartError { text: text.to_string(), retryable: false });
                }
                return;
            }
        };
        let (name, link) = form;
        // Имя запоминается: при следующем запуске оно уже стоит в поле.
        self.settings.name = name.clone();
        self.save_settings();
        self.link = link.clone();
        // Окно настроек закрывается: после входа его черновик устарел бы, и «Сохранить»
        // записал бы старые значения поверх новых.
        self.close_settings();
        let (commands, receiver) = mpsc::unbounded_channel();
        self.commands = Some(commands);
        session::spawn_by_link(link, name, self.tx.clone(), receiver, self.rt.handle());
        self.screen = Screen::Connecting;
    }

    fn create_meeting(&mut self) {
        let Screen::Start(form) = &self.screen else {
            return;
        };
        if form.busy {
            return;
        }
        // Без адреса сервера или секрета организатора встречу не создать: просим недостающее.
        let Some(server) = service_base(&self.settings.server_url) else {
            self.open_settings(Some(start_screen::HINT_NO_SERVER));
            return;
        };
        if self.settings.organizer_secret.is_empty() {
            self.open_settings(Some(start_screen::HINT_NO_SECRET));
            return;
        }
        if let Screen::Start(form) = &mut self.screen {
            form.busy = true;
            form.error = None;
        }
        let secret = self.settings.organizer_secret.clone();
        let tx = self.create_tx.clone();
        self.rt.spawn(async move {
            let result = tokio::task::spawn_blocking(move || crate::api::create_room(&server, &secret))
                .await
                .unwrap_or(Err(ApiError::BadResponse));
            let _ = tx.send(result);
        });
    }

    fn open_settings(&mut self, hint: Option<&'static str>) {
        self.draft = self.settings.clone();
        self.settings_open = true;
        self.settings_hint = hint;
        self.settings_error = None;
    }

    fn save_settings(&mut self) {
        if let Err(error) = self.settings.save(&self.settings_path) {
            log::warn!("{error}");
        }
    }

    fn close_settings(&mut self) {
        self.settings_open = false;
        self.settings_hint = None;
        self.settings_error = None;
    }

    fn apply_settings(&mut self, action: SettingsAction) {
        match action {
            SettingsAction::Close => self.close_settings(),
            SettingsAction::Save => {
                let mut settings = self.draft.clone();
                settings.server_url = settings.server_url.trim().to_string();
                settings.organizer_secret = settings.organizer_secret.trim().to_string();
                // В поле могли вставить ссылку целиком: берём из неё адрес сервиса.
                if !settings.server_url.is_empty() {
                    match service_base(&settings.server_url) {
                        Some(base) => settings.server_url = base,
                        None => {
                            self.settings_error = Some(start_screen::BAD_SERVER_URL.to_string());
                            return;
                        }
                    }
                }
                match settings.save(&self.settings_path) {
                    Ok(()) => {
                        self.settings = settings;
                        self.close_settings();
                        // Ошибка на стартовом экране могла быть из-за настроек: снимаем её.
                        if let Screen::Start(form) = &mut self.screen {
                            form.error = None;
                        }
                    }
                    Err(error) => self.settings_error = Some(error.to_string()),
                }
            }
        }
    }

    fn apply_start(&mut self, action: StartAction) {
        match action {
            StartAction::Join | StartAction::Retry => self.join(),
            StartAction::OpenSettings => self.open_settings(None),
            StartAction::CreateMeeting => self.create_meeting(),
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

/// `%APPDATA%\kiotalk\config.toml`; на других системах — каталог настроек пользователя.
fn settings_path() -> PathBuf {
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA").map_or_else(|| std::env::temp_dir(), PathBuf::from);
        return base.join(APP_NAME).join("config.toml");
    }
    let base = match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => std::env::home_dir().unwrap_or_else(std::env::temp_dir).join(".config"),
    };
    base.join(APP_NAME).join("config.toml")
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.pump_events();
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut start_actions = Vec::new();
        let mut room_actions = Vec::new();
        match &mut self.screen {
            Screen::Start(form) => start_actions = start_screen::show(ui, form),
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
        for action in start_actions {
            self.apply_start(action);
        }
        for action in room_actions {
            self.apply_room(ui.ctx(), action);
        }
        if self.settings_open {
            let actions = start_screen::show_settings(
                ui.ctx(),
                &mut self.draft,
                self.settings_hint,
                self.settings_error.as_deref(),
                self.settings_hint == Some(start_screen::HINT_FIRST_RUN),
            );
            for action in actions {
                self.apply_settings(action);
            }
        }
    }
}

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use kiotalk_core::{APP_NAME, link::Link, settings::Settings};
use tokio::sync::mpsc;

use crate::api::{ApiError, ServerInfo};
use crate::room_screen::{self, ExitAction, RoomAction, RoomState, ScreenTexture, SourcePicker};
use crate::screen_cursor::{CursorState, CursorView};
use crate::screen_view::{LatestFrame, ScreenTarget};
use crate::session::{
    self, Device, ParticipantRow, RecordingState, SessionCommand, SessionSink, Sharing, Target, UiEvent,
};
use crate::start_screen::{self, StartAction, StartError, StartForm, validate_join_form};

/// Результат проверки ссылки у сервиса: из фоновой задачи в окно.
type LookupResult = Result<ServerInfo, ApiError>;

/// Столько окно ждёт выхода из встречи после подтверждения: не отпустила — закрывается и так.
const EXIT_GRACE: Duration = Duration::from_secs(5);

enum Screen {
    Start(StartForm),
    /// Сервис проверяет ссылку, затем сессия подключает комнату.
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
    /// Включён ли RNNoise в тракте микрофона.
    noise_suppression: bool,
    /// Включено ли улучшенное шумоподавление (DeepFilterNet 3).
    enhanced_noise_suppression: bool,
    recording: RecordingState,
    /// Кто из остальных участников пишет встречу.
    recorders: Vec<String>,
    /// Показ своего экрана.
    sharing: Sharing,
    /// Чей экран смотрят; `None` — «Ничего».
    watching: Option<String>,
    /// Выбор источника показа.
    picker: SourcePicker,
    /// Кадр показываемого экрана в текстуре.
    screen: ScreenTexture,
    /// Нарисованный курсор: сглаживание и скрытие.
    cursor_view: CursorView,
    notice: Option<String>,
}

impl RoomView {
    fn new(room: String, noise_suppression: bool, enhanced_noise_suppression: bool) -> Self {
        Self {
            room,
            connection: session::CONNECTION_CONNECTED.to_string(),
            participants: Vec::new(),
            microphones: Vec::new(),
            outputs: Vec::new(),
            microphone: None,
            output: None,
            noise_suppression,
            enhanced_noise_suppression,
            recording: RecordingState::Idle,
            recorders: Vec::new(),
            sharing: Sharing::Idle,
            watching: None,
            picker: SourcePicker::Closed,
            screen: ScreenTexture::default(),
            cursor_view: CursorView::default(),
            notice: None,
        }
    }
}

pub struct App {
    rt: tokio::runtime::Runtime,
    /// Просит окно перерисоваться, когда из сессии пришёл кадр экрана.
    ctx: egui::Context,
    /// Последний кадр показываемого экрана; им сессия текущей встречи делится с окном.
    frames: Arc<LatestFrame>,
    /// Цель уменьшения кадров показа; её окно пишет, задача приёма читает.
    screen_target: Arc<ScreenTarget>,
    /// Последние образцы курсора показа; сессия пишет, окно читает.
    cursor: Arc<CursorState>,
    tx: mpsc::UnboundedSender<UiEvent>,
    rx: mpsc::UnboundedReceiver<UiEvent>,
    /// Ответы сервиса на проверку ссылки.
    lookup_tx: mpsc::UnboundedSender<LookupResult>,
    lookup_rx: mpsc::UnboundedReceiver<LookupResult>,
    /// Канал команд текущей сессии; `None`, пока встречи нет.
    commands: Option<mpsc::UnboundedSender<SessionCommand>>,
    settings: Settings,
    settings_path: PathBuf,
    /// Ссылка, по которой входят: её копирует «Пригласить» во встрече.
    link: Option<Link>,
    screen: Screen,
    /// Открыт вопрос о выходе во время записи.
    confirm_exit: bool,
    /// Выход подтверждён, но встречу ещё не отпустило: закроемся не позже этого момента.
    exit_by: Option<Instant>,
    /// Окно закрывается: записи больше нет, файлы закрыты.
    closing: bool,
}

impl App {
    pub fn new(ctx: egui::Context) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("не удалось запустить tokio");
        let (tx, rx) = mpsc::unbounded_channel();
        let (lookup_tx, lookup_rx) = mpsc::unbounded_channel();

        let settings_path = settings_path();
        let (settings, settings_error) = match Settings::load(&settings_path) {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error.to_string())),
        };
        let mut form = StartForm::new(&settings.name);
        // Файл настроек не читается: пользователь узнаёт об этом сразу и вводит имя заново.
        form.error = settings_error.map(|text| StartError { text, retryable: false });
        Self {
            rt,
            ctx,
            frames: Arc::default(),
            screen_target: Arc::default(),
            cursor: Arc::default(),
            tx,
            rx,
            lookup_tx,
            lookup_rx,
            commands: None,
            settings,
            settings_path,
            link: None,
            screen: Screen::Start(form),
            confirm_exit: false,
            exit_by: None,
            closing: false,
        }
    }

    /// Идёт ли запись прямо сейчас: её нельзя оборвать закрытием окна без вопроса.
    fn recording_active(&self) -> bool {
        matches!(&self.screen, Screen::InRoom(view) if matches!(view.recording, RecordingState::Active(_)))
    }

    fn send_command(&mut self, command: SessionCommand) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    fn pump_events(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.apply_event(event);
        }
        while let Ok(result) = self.lookup_rx.try_recv() {
            self.apply_lookup(result);
        }
    }

    fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Connected { room } => {
                // Адрес сервера уже подставлен в `enter_server`; состояние трактов — из настроек.
                self.screen = Screen::InRoom(RoomView::new(
                    room,
                    self.settings.noise_suppression_on,
                    self.settings.enhanced_noise_suppression_on,
                ));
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
            UiEvent::Recording(state) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.recording = state;
                }
            }
            UiEvent::Recorders(names) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.recorders = names;
                }
            }
            UiEvent::Notice(text) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.notice = Some(text);
                }
            }
            UiEvent::EnhancedNoiseSuppression(on) => {
                // Тракт сам выключил улучшенное шумоподавление (ошибка) — окно синхронизируется.
                self.settings.enhanced_noise_suppression_on = on;
                self.save_settings();
                if let Screen::InRoom(view) = &mut self.screen {
                    view.enhanced_noise_suppression = on;
                }
            }
            UiEvent::CaptureSources(sources) => {
                // Список нужен, только пока пользователь его ждёт: после «Отмена» окно не открывается.
                if let Screen::InRoom(view) = &mut self.screen {
                    if view.picker == SourcePicker::Loading {
                        view.picker = match sources {
                            Ok(sources) => SourcePicker::Listed(sources),
                            Err(error) => SourcePicker::Failed(error),
                        };
                    }
                }
            }
            UiEvent::Sharing(sharing) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.sharing = sharing;
                }
            }
            UiEvent::Watching(identity) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    // Другой экран: кадр прежнего не должен остаться на его месте.
                    if view.watching != identity {
                        view.watching = identity;
                        view.screen.clear();
                    }
                }
            }
            // Встречу отпустила, запись закрыта: после подтверждённого выхода окно закрывается.
            UiEvent::Left { notice } => {
                self.back_to_start(notice, false);
                self.closing |= self.exit_by.take().is_some();
            }
            UiEvent::JoinFailed(error) => self.back_to_start(error.text(), error.retryable()),
        }
    }

    fn apply_lookup(&mut self, result: LookupResult) {
        match result {
            Ok(server) => self.enter_server(server),
            Err(error) => self.back_to_start(error.text(), error.retryable()),
        }
    }

    /// Ссылка верна: сервер запоминается, сессия берёт токен и подключается к комнате.
    fn enter_server(&mut self, server: ServerInfo) {
        let Some(link) = self.link.clone() else {
            return;
        };
        let Some(room) = server.rooms.into_iter().next() else {
            return self.back_to_start(ApiError::BadResponse.text(), ApiError::BadResponse.retryable());
        };
        // «Войти» ставит сервер первым в список — новый добавляет. Адрес сервиса берётся
        // из первой ссылки, по которой вошли, если его ещё не задали.
        if self.settings.server_url.is_empty() {
            self.settings.server_url = link.base.clone();
        }
        self.settings.touch_server(&server.server.id, &server.server.name, &link.url());
        self.save_settings();
        let target = Target { link, server_name: server.server.name, room_id: room.id, room_name: room.name };
        let (commands, receiver) = mpsc::unbounded_channel();
        self.commands = Some(commands);
        // Своя очередь кадров на каждую встречу: кадры прежней не попадают в новую.
        let frames = Arc::new(LatestFrame::default());
        self.frames = frames.clone();
        let screen_target = Arc::new(ScreenTarget::default());
        self.screen_target = screen_target.clone();
        let cursor = Arc::new(CursorState::default());
        self.cursor = cursor.clone();
        let sink = SessionSink { events: self.tx.clone(), repaint: self.ctx.clone(), frame: frames, screen: screen_target, cursor };
        // Микрофон входит в сохранённом состоянии: выключенный не публикуется вовсе,
        // вместо публикации с немедленным снятием.
        session::spawn(
            target,
            self.settings.name.clone(),
            self.settings.microphone_on,
            self.settings.noise_suppression_on,
            self.settings.enhanced_noise_suppression_on,
            sink,
            receiver,
            self.rt.handle(),
        );
    }

    /// Возвращает на стартовый экран, сохраняя имя и ссылку. Вопрос о выходе снимается:
    /// записи больше нет, и на стартовом экране он не нужен.
    fn back_to_start(&mut self, text: String, retryable: bool) {
        self.commands = None;
        self.confirm_exit = false;
        self.screen = Screen::Start(StartForm {
            name: self.settings.name.clone(),
            link: self.link.as_ref().map_or_else(String::new, Link::url),
            error: (!text.is_empty()).then(|| StartError { text, retryable }),
        });
    }

    fn join(&mut self) {
        let Screen::Start(form) = &self.screen else {
            return;
        };
        let (name, link) = match validate_join_form(&form.name, &form.link) {
            Ok(form) => form,
            Err(text) => {
                if let Screen::Start(form) = &mut self.screen {
                    form.error = Some(StartError { text: text.to_string(), retryable: false });
                }
                return;
            }
        };
        // Имя запоминается: при следующем запуске оно уже стоит в поле.
        self.settings.name = name;
        self.save_settings();
        self.link = Some(link.clone());
        let tx = self.lookup_tx.clone();
        self.rt.spawn(async move {
            let result =
                tokio::task::spawn_blocking(move || crate::api::fetch_server(&link)).await.unwrap_or(Err(ApiError::BadResponse));
            let _ = tx.send(result);
        });
        self.screen = Screen::Connecting;
    }

    fn save_settings(&mut self) {
        if let Err(error) = self.settings.save(&self.settings_path) {
            log::warn!("{error}");
        }
    }

    /// Реакция на ответ в вопросе о выходе во время записи.
    fn apply_exit(&mut self, action: ExitAction) {
        self.confirm_exit = false;
        if action == ExitAction::Leave {
            self.exit_by = Some(Instant::now() + EXIT_GRACE);
            // Сессия закроет запись до выхода из комнаты; окно дождётся события `Left`.
            self.send_command(SessionCommand::Leave);
        }
    }

    /// Загружает в текстуру новейший кадр показываемого экрана, если он пришёл.
    fn refresh_screen(&mut self, ctx: &egui::Context) {
        if let Screen::InRoom(view) = &mut self.screen {
            view.screen.refresh(ctx, &self.frames, &self.screen_target);
        }
    }

    fn apply_room(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame, action: RoomAction) {
        let command = match action {
            RoomAction::CopyLink => {
                ui.ctx().copy_text(self.link.as_ref().map_or_else(String::new, Link::url));
                return;
            }
            RoomAction::StartRecording => {
                // Диалог системный и модальный: окно ждёт выбора, встреча в это время идёт.
                if let Some(parent) = pick_recording_folder(frame) {
                    self.send_command(SessionCommand::StartRecording { parent });
                }
                return;
            }
            RoomAction::StopRecording => SessionCommand::StopRecording,
            RoomAction::PickScreenSource => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.picker = SourcePicker::Loading;
                }
                self.send_command(SessionCommand::ListCaptureSources);
                return;
            }
            RoomAction::StartScreenShare(target) => {
                if let Screen::InRoom(view) = &mut self.screen {
                    view.picker = SourcePicker::Closed;
                    view.sharing = Sharing::Starting;
                }
                self.send_command(SessionCommand::StartScreenShare { target });
                return;
            }
            RoomAction::StopScreenShare => SessionCommand::StopScreenShare,
            RoomAction::Watch(identity) => SessionCommand::Watch(identity),
            RoomAction::ToggleMicrophone => {
                let on = match &self.screen {
                    Screen::InRoom(view) => !view.participants.iter().any(|row| row.is_self && row.microphone_on),
                    _ => false,
                };
                // Состояние запоминается: следующий вход сразу публикует микрофон в нём.
                self.settings.microphone_on = on;
                self.save_settings();
                SessionCommand::SetMicrophone(on)
            }
            RoomAction::ToggleNoiseSuppression => {
                // Состояние запоминается: следующий вход стартует тракт с тем же фильтром.
                self.settings.noise_suppression_on = !self.settings.noise_suppression_on;
                self.save_settings();
                if let Screen::InRoom(view) = &mut self.screen {
                    view.noise_suppression = self.settings.noise_suppression_on;
                }
                SessionCommand::SetNoiseSuppression(self.settings.noise_suppression_on)
            }
            RoomAction::ToggleEnhancedNoiseSuppression => {
                // Состояние запоминается: следующий вход стартует тракт с тем же тумблером.
                self.settings.enhanced_noise_suppression_on = !self.settings.enhanced_noise_suppression_on;
                self.save_settings();
                if let Screen::InRoom(view) = &mut self.screen {
                    view.enhanced_noise_suppression = self.settings.enhanced_noise_suppression_on;
                }
                SessionCommand::SetEnhancedNoiseSuppression(self.settings.enhanced_noise_suppression_on)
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
        self.send_command(command);
    }
}

/// Системный выбор папки для записи: записи кладутся в её подпапку. По умолчанию — `Документы\Kiotalk`.
fn pick_recording_folder(frame: &eframe::Frame) -> Option<PathBuf> {
    let dialog = rfd::FileDialog::new().set_title("Куда сохранить запись");
    // Папки по умолчанию может ещё не быть: создаём, чтобы диалог открылся сразу в ней.
    let dialog = match default_recording_folder().filter(|folder| std::fs::create_dir_all(folder).is_ok()) {
        Some(folder) => dialog.set_directory(folder),
        None => dialog,
    };
    dialog.set_parent(frame).pick_folder()
}

/// `Документы\Kiotalk`.
fn default_recording_folder() -> Option<PathBuf> {
    dirs::document_dir().map(|documents| documents.join(kiotalk_core::RECORDINGS_DIR))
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
        self.refresh_screen(ctx);
        // Встреча не отпустила за отведённое время: закрываемся, запись к этому моменту цела.
        if self.exit_by.is_some_and(|by| Instant::now() >= by) {
            self.exit_by = None;
            self.closing = true;
        }
        if self.closing {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if ctx.input(|i| i.viewport().close_requested()) && self.recording_active() {
            // Идёт запись: закрытие отменяется, и окно спрашивает пользователя.
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.confirm_exit = true;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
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
                        noise_suppression: view.noise_suppression,
                        enhanced_noise_suppression: view.enhanced_noise_suppression,
                        recording: &view.recording,
                        recorders: &view.recorders,
                        sharing: &view.sharing,
                        watching: view.watching.as_deref(),
                        notice: view.notice.as_deref(),
                    },
                    &mut view.picker,
                    &view.screen,
                    &self.screen_target,
                    &self.cursor,
                    &mut view.cursor_view,
                );
            }
        }
        // «Войти» и «Повторить» входят с теми же именем и ссылкой.
        if start_actions.iter().any(|action| matches!(action, StartAction::Join | StartAction::Retry)) {
            self.join();
        }
        for action in room_actions {
            self.apply_room(ui, frame, action);
        }
        if self.confirm_exit {
            for action in room_screen::show_exit_confirmation(ui.ctx()) {
                self.apply_exit(action);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;
    use crate::api::{RoomInfo, ServerBrief};
    use crate::screen_capture::{CaptureKind, CaptureTarget};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// Свой файл настроек на тест: окно сохраняет в него список серверов.
    fn settings_path() -> PathBuf {
        let unique = format!("kiotalk-app-{}-{}.toml", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        std::env::temp_dir().join(unique)
    }

    fn link() -> Link {
        Link::parse("https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq").unwrap()
    }

    fn server() -> ServerInfo {
        ServerInfo {
            server: ServerBrief { id: "Ab3xYzQwEr12".into(), name: "Штаб".into() },
            rooms: vec![RoomInfo { id: "default".into(), name: "Default".into() }],
        }
    }

    /// Идёт ли запись: её нельзя оборвать закрытием окна без вопроса.
    #[test]
    fn only_active_recording_blocks_closing() {
        let room = |recording| Screen::InRoom(RoomView { recording, ..RoomView::new("Default".to_string(), false, false) });
        for (screen, active) in [
            (room(RecordingState::Active(PathBuf::from("C:/Записи"))), true),
            (room(RecordingState::Finished(PathBuf::from("C:/Записи"))), false),
            (room(RecordingState::Idle), false),
            (Screen::Connecting, false),
        ] {
            assert_eq!(app_with_screen(screen).recording_active(), active);
        }
    }

    #[test]
    fn exit_question_does_not_outlive_the_meeting() {
        let mut app = app_with_screen(Screen::InRoom(RoomView::new("Default".to_string(), false, false)));
        app.confirm_exit = true;
        let _ = app.tx.send(UiEvent::Left { notice: String::new() });
        app.pump_events();
        assert!(matches!(app.screen, Screen::Start(_)));
        assert!(!app.confirm_exit, "вопрос о выходе остался на стартовом экране");
    }

    #[test]
    fn checked_link_remembers_the_server_and_hands_the_room_to_the_session() {
        let path = settings_path();
        let mut app = app_with_screen(Screen::Connecting);
        app.settings_path = path.clone();
        app.link = Some(link());
        let _ = app.lookup_tx.send(Ok(server()));
        app.pump_events();
        let remembered = kiotalk_core::settings::RememberedServer {
            id: "Ab3xYzQwEr12".into(),
            name: "Штаб".into(),
            url: "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq".into(),
        };
        assert_eq!(app.settings.servers, vec![remembered.clone()], "«Войти» ставит сервер в список");
        assert_eq!(app.settings.server_url, "https://<service-domain>", "адрес сервиса — из первой ссылки");
        assert!(app.commands.is_some(), "сессия комнаты запущена");
        // Список серверов переживёт перезапуск: он в файле настроек.
        assert_eq!(Settings::load(&path).unwrap().servers, vec![remembered]);
        // Повторный вход по той же ссылке не дублирует сервер.
        app.screen = Screen::Connecting;
        let _ = app.lookup_tx.send(Ok(server()));
        app.pump_events();
        assert_eq!(app.settings.servers.len(), 1);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn failed_link_check_returns_to_start_with_the_spec_text() {
        let mut app = app_with_screen(Screen::Connecting);
        app.link = Some(link());
        let _ = app.lookup_tx.send(Err(ApiError::InvalidLink));
        app.pump_events();
        let Screen::Start(form) = &app.screen else {
            panic!("ожидается стартовый экран");
        };
        assert_eq!(form.error, Some(StartError { text: "Ссылка неверна. Попросите её у участников сервера.".into(), retryable: false }));
        // Ссылка остаётся в поле: её можно поправить.
        assert_eq!(form.link, "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq");

        app.screen = Screen::Connecting;
        let _ = app.lookup_tx.send(Err(ApiError::ServerUnavailable));
        app.pump_events();
        let Screen::Start(form) = &app.screen else {
            panic!("ожидается стартовый экран");
        };
        assert_eq!(form.error, Some(StartError { text: "Сервер недоступен".into(), retryable: true }), "недоступному — «Повторить»");
    }

    #[test]
    fn server_without_rooms_is_an_unreadable_answer() {
        let mut app = app_with_screen(Screen::Connecting);
        app.link = Some(link());
        let mut empty = server();
        empty.rooms.clear();
        let _ = app.lookup_tx.send(Ok(empty));
        app.pump_events();
        let Screen::Start(form) = &app.screen else {
            panic!("ожидается стартовый экран");
        };
        assert_eq!(form.error, Some(StartError { text: "Сервер вернул нечитаемый ответ".into(), retryable: false }));
        assert!(app.commands.is_none(), "сессии без комнаты нет");
        assert!(app.settings.servers.is_empty(), "сервер без комнат не запоминается");
    }

    #[test]
    fn screen_events_update_the_room_view() {
        let mut app = app_with_screen(Screen::InRoom(RoomView::new("Default".to_string(), false, false)));
        let Screen::InRoom(view) = &mut app.screen else {
            panic!("встреча открыта");
        };
        view.picker = SourcePicker::Loading;
        let target = CaptureTarget { kind: CaptureKind::Screen, id: 1, label: "Монитор 1".to_string() };
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Active("Монитор 1".to_string())));
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![target.clone()])));
        app.pump_events();
        let Screen::InRoom(view) = &app.screen else {
            panic!("встреча открыта");
        };
        assert_eq!(view.sharing, Sharing::Active("Монитор 1".to_string()));
        assert_eq!(view.watching.as_deref(), Some("a"));
        assert_eq!(view.picker, SourcePicker::Listed(vec![target]));
    }

    #[test]
    fn source_list_opens_only_a_picker_that_is_waiting() {
        let mut app = app_with_screen(Screen::InRoom(RoomView::new("Default".to_string(), false, false)));
        let target = CaptureTarget { kind: CaptureKind::Window, id: 7, label: "Документ".to_string() };
        // Пользователь уже передумал: список не открывает окно заново.
        let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![target])));
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Starting));
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Idle));
        app.pump_events();
        let Screen::InRoom(view) = &app.screen else {
            panic!("встреча открыта");
        };
        assert_eq!(view.picker, SourcePicker::Closed);
        assert_eq!(view.sharing, Sharing::Idle);
    }

    #[test]
    fn new_frame_reaches_the_texture_until_the_choice_changes() {
        let mut app = app_with_screen(Screen::InRoom(RoomView::new("Default".to_string(), false, false)));
        let Screen::InRoom(view) = &mut app.screen else {
            panic!("встреча открыта");
        };
        view.watching = Some("a".to_string());
        app.frames.replace(app.frames.generation(), (8, 8), egui::ColorImage::filled([8, 8], egui::Color32::WHITE));
        let ctx = app.ctx.clone();
        app.refresh_screen(&ctx);
        let Screen::InRoom(view) = &app.screen else {
            panic!("встреча открыта");
        };
        assert_eq!(view.screen.size(), Some((8, 8)), "кадр загружен в текстуру");

        // Тот же выбор повторно: кадр остаётся.
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        app.pump_events();
        let Screen::InRoom(view) = &app.screen else {
            panic!("встреча открыта");
        };
        assert_eq!(view.screen.size(), Some((8, 8)));

        // Другой выбор: прежний кадр сбрасывается.
        let _ = app.tx.send(UiEvent::Watching(Some("b".to_string())));
        app.pump_events();
        let Screen::InRoom(view) = &app.screen else {
            panic!("встреча открыта");
        };
        assert_eq!(view.watching.as_deref(), Some("b"));
        assert_eq!(view.screen.size(), None, "кадр прежнего экрана сброшен");
    }

    /// Приложение с заданным экраном, без чтения настроек пользователя.
    fn app_with_screen(screen: Screen) -> App {
        let (tx, rx) = mpsc::unbounded_channel();
        let (lookup_tx, lookup_rx) = mpsc::unbounded_channel();
        App {
            rt: tokio::runtime::Builder::new_current_thread().build().unwrap(),
            ctx: egui::Context::default(),
            frames: Arc::default(),
            screen_target: Arc::default(),
            cursor: Arc::default(),
            tx,
            rx,
            lookup_tx,
            lookup_rx,
            commands: None,
            settings: Settings::default(),
            settings_path: settings_path(),
            link: None,
            screen,
            confirm_exit: false,
            exit_by: None,
            closing: false,
        }
    }
}

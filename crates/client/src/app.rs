use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use kiotalk_core::{
    APP_NAME,
    link::{Link, service_base},
    settings::Settings,
};
use tokio::sync::mpsc;

use crate::api::{ApiError, Created, ServerInfo};
use crate::connect_screen::{Connect, ConnectAction};
use crate::devices::{DeviceChoice, LobbyAudio};
use crate::link_check::LinkCheck;
use crate::lobby_screen::{Lobby, LobbyAction};
use crate::room_screen::{ExitAction, RoomAction, RoomState, ScreenTexture, SourcePicker};
use crate::screen_cursor::{CursorState, CursorView};
use crate::screen_view::{LatestFrame, ScreenTarget};
use crate::servers_screen::{Servers, ServersAction, Status};
use crate::session::{
    self, Device, JoinError, ParticipantRow, RecordingState, SessionCommand, SessionSink, Sharing, Target, UiEvent,
};
use crate::toasts::Toasts;

/// Столько окно ждёт выхода из встречи после подтверждения: не отпустила — закрывается и так.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// Ответ сервиса на проверку ссылки при запуске и «Повторить»: из фоновой задачи в окно.
/// `link` — какую ссылку проверяли: пока ответ шёл, экран мог смениться.
struct LookupOutcome {
    link: Link,
    result: Result<ServerInfo, ApiError>,
}

/// Ответ сервиса на проверку ссылки на экране «Добавить сервер»: экран сам отбрасывает
/// ответы про другие ссылки, окну достаточно вернуть пару.
type CheckOutcome = (Link, Result<ServerInfo, ApiError>);

/// Ответ опроса лобби: список участников комнаты.
struct ParticipantsOutcome {
    room_id: String,
    result: Result<Vec<crate::api::ApiParticipant>, ApiError>,
}

enum Screen {
    Servers(Servers),
    Connect(Connect),
    /// Сервис признал ссылку: лобби, из него — вход в комнату.
    Server(ServerState),
}

/// Состояние открытого сервера: ссылка, сведения сервиса и что на экране — лобби или комната.
struct ServerState {
    link: Link,
    info: ServerInfo,
    view: ServerView,
}

enum ServerView {
    Lobby(Lobby),
    Room(RoomView),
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

/// Желаемый вид окна по экрану (P5): заголовок, размер, минимум.
#[derive(Clone, Debug, PartialEq)]
struct DesiredWindow {
    title: String,
    size: (f32, f32),
    min: (f32, f32),
}

pub struct App {
    rt: tokio::runtime::Runtime,
    /// Просит окно перерисоваться, когда из сессии пришёл кадр экрана; буфер обмена.
    ctx: egui::Context,
    /// Последний кадр показываемого экрана; им сессия текущей встречи делится с окном.
    frames: Arc<LatestFrame>,
    /// Цель уменьшения кадров показа; её окно пишет, задача приёма читает.
    screen_target: Arc<ScreenTarget>,
    /// Последние образцы курсора показа; сессия пишет, окно читает.
    cursor: Arc<CursorState>,
    tx: mpsc::UnboundedSender<UiEvent>,
    rx: mpsc::UnboundedReceiver<UiEvent>,
    /// Ответы сервиса на проверку ссылки при запуске и «Повторить».
    lookup_tx: mpsc::UnboundedSender<LookupOutcome>,
    lookup_rx: mpsc::UnboundedReceiver<LookupOutcome>,
    /// Ответы сервиса на проверку ссылки на экране «Добавить сервер».
    check_tx: mpsc::UnboundedSender<CheckOutcome>,
    check_rx: mpsc::UnboundedReceiver<CheckOutcome>,
    /// Ответы опроса лобби.
    participants_tx: mpsc::UnboundedSender<ParticipantsOutcome>,
    participants_rx: mpsc::UnboundedReceiver<ParticipantsOutcome>,
    /// Ответы сервиса на создание сервера.
    created_tx: mpsc::UnboundedSender<Result<Created, ApiError>>,
    created_rx: mpsc::UnboundedReceiver<Result<Created, ApiError>>,
    /// Канал команд текущей сессии; `None`, пока встречи нет.
    commands: Option<mpsc::UnboundedSender<SessionCommand>>,
    settings: Settings,
    settings_path: PathBuf,
    screen: Screen,
    /// Состояние экрана «Добавить сервер» между посещениями: «Назад» и повторное
    /// «Добавить сервер» сохраняют уже введённое (зонтик, шаг 2, п. 4).
    connect: Option<Connect>,
    /// Ссылка, ушедшая в последнюю проверку при запуске или «Повторить»: её ждёт ответ.
    pending_link: Option<Link>,
    /// Выбор устройств: селекты лобби и комнаты пишут его, вход в комнату применяет
    /// к сессии. Живёт до закрытия приложения и в `config.toml` не пишется (решение 10).
    choice: DeviceChoice,
    /// Короткие уведомления внизу слева.
    toasts: Toasts,
    /// Применённый вид окна: команды шлются только при смене экрана.
    window: Option<DesiredWindow>,
    /// Открыт вопрос о выходе во время записи.
    confirm_exit: bool,
    /// Выход подтверждён, но встречу ещё не отпустило: закроемся не позже этого момента.
    exit_by: Option<Instant>,
    /// Окно закрывается: записи больше нет, файлы закрыты.
    closing: bool,
}

impl App {
    pub fn new(ctx: egui::Context) -> Self {
        crate::theme::install(&ctx);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("не удалось запустить tokio");
        let (tx, rx) = mpsc::unbounded_channel();
        let (lookup_tx, lookup_rx) = mpsc::unbounded_channel();
        let (check_tx, check_rx) = mpsc::unbounded_channel();
        let (participants_tx, participants_rx) = mpsc::unbounded_channel();
        let (created_tx, created_rx) = mpsc::unbounded_channel();

        let settings_path = settings_path();
        let (settings, settings_error) = match Settings::load(&settings_path) {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error.to_string())),
        };
        let mut app = Self {
            rt,
            ctx,
            frames: Arc::default(),
            screen_target: Arc::default(),
            cursor: Arc::default(),
            tx,
            rx,
            lookup_tx,
            lookup_rx,
            check_tx,
            check_rx,
            participants_tx,
            participants_rx,
            created_tx,
            created_rx,
            commands: None,
            settings,
            settings_path,
            screen: Screen::Servers(Servers::default()),
            connect: None,
            pending_link: None,
            choice: DeviceChoice::default(),
            toasts: Toasts::default(),
            window: None,
            confirm_exit: false,
            exit_by: None,
            closing: false,
        };
        // Файл настроек не читается: пользователь узнаёт об этом тостом, дальше — пустой список.
        if let Some(error) = settings_error {
            log::warn!("{error}");
            app.toasts.push(error);
        }
        app.launch();
        app
    }

    /// Запуск (8.4, решение 3): пустой список — «Ваши серверы»; с серверами — окно
    /// открывается проверкой ссылки первого: её ответ и откроет лобби.
    fn launch(&mut self) {
        self.screen = Screen::Servers(Servers::default());
        let Some(first) = self.settings.servers.first().cloned() else {
            return;
        };
        match Link::parse(&first.url) {
            Ok(link) => self.check_link(link),
            Err(_) => self.dead_link(&first.url),
        }
    }

    /// Проверка ссылки сервиса при запуске, входе по строке списка и «Повторить»:
    /// запрос на канал, экран показывает «Проверяем ссылку…», пока не придёт ответ.
    fn check_link(&mut self, link: Link) {
        self.pending_link = Some(link.clone());
        if let Screen::Servers(servers) = &mut self.screen {
            servers.status = Status::Checking;
        }
        let tx = self.lookup_tx.clone();
        self.rt.spawn(async move {
            let checked = link.clone();
            let result = tokio::task::spawn_blocking(move || crate::api::fetch_server(&checked))
                .await
                .unwrap_or(Err(ApiError::BadResponse));
            let _ = tx.send(LookupOutcome { link, result });
        });
    }

    /// Ссылка последней проверки при запуске или «Повторить»; `None`, пока проверки нет.
    #[cfg(test)]
    fn pending_link(&self) -> Option<Link> {
        self.pending_link.clone()
    }

    /// Ссылка из списка настроек не читается: она могла испортиться только в файле,
    /// отредактированном руками, — показывает тот же отказ, что и сервис. Разбираемой
    /// ссылки нет, поэтому в строке состояния заглушка с пустым секретом: «Повторить»
    /// повторит проверку и снова честно покажет отказ.
    fn dead_link(&mut self, url: &str) {
        let link = Link { base: service_base(url).unwrap_or_default(), secret: String::new() };
        if let Screen::Servers(servers) = &mut self.screen {
            servers.status = Status::Failed { link, error: ApiError::InvalidLink };
        }
    }

    /// Идёт ли запись прямо сейчас: её нельзя оборвать закрытием окна без вопроса.
    fn recording_active(&self) -> bool {
        matches!(
            &self.screen,
            Screen::Server(state) if matches!(&state.view, ServerView::Room(view) if matches!(view.recording, RecordingState::Active(_)))
        )
    }

    /// Комната открытой встречи, если она на экране.
    fn room_view(&mut self) -> Option<&mut RoomView> {
        match &mut self.screen {
            Screen::Server(state) => match &mut state.view {
                ServerView::Room(view) => Some(view),
                ServerView::Lobby(_) => None,
            },
            _ => None,
        }
    }

    /// Аудио лобби: тракт и платформенное аудио стартуют в tokio-контексте. Выбор
    /// устройств восстанавливается — он живёт, пока открыто приложение (решение 10).
    fn lobby_audio(&mut self) -> LobbyAudio {
        let _guard = self.rt.enter();
        let mut audio = LobbyAudio::start(
            self.settings.microphone_on,
            self.settings.noise_suppression_on,
            self.settings.enhanced_noise_suppression_on,
        );
        audio.select_microphone(self.choice.microphone.clone());
        audio.select_output(self.choice.output.clone());
        // Не переключившееся устройство (исчезло) из выбора уходит: выбор — то, что звучит.
        self.choice = audio.choice.clone();
        audio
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
        while let Ok(outcome) = self.lookup_rx.try_recv() {
            self.apply_lookup(outcome);
        }
        while let Ok((link, result)) = self.check_rx.try_recv() {
            if let Screen::Connect(connect) = &mut self.screen {
                connect.check.set_result(&link, &result);
            }
        }
        while let Ok(outcome) = self.participants_rx.try_recv() {
            self.apply_participants(outcome);
        }
        while let Ok(result) = self.created_rx.try_recv() {
            self.apply_created(result);
        }
    }

    fn apply_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::Connected { room } => self.room_connected(room),
            UiEvent::ConnectionChanged(state) => {
                if let Some(view) = self.room_view() {
                    view.connection = state;
                }
            }
            UiEvent::Participants(rows) => {
                if let Some(view) = self.room_view() {
                    view.participants = rows;
                }
            }
            UiEvent::Devices { microphones, outputs, microphone, output } => {
                if let Some(view) = self.room_view() {
                    view.microphones = microphones;
                    view.outputs = outputs;
                    view.microphone = microphone.clone();
                    view.output = output.clone();
                }
                // Сессия отчиталась фактическим выбором (по спискам устройств) — он и
                // есть выбор приложения: лобби и следующий вход начнутся с него.
                self.choice = DeviceChoice { microphone, output };
            }
            UiEvent::Recording(state) => {
                if let Some(view) = self.room_view() {
                    view.recording = state;
                }
            }
            UiEvent::Recorders(names) => {
                if let Some(view) = self.room_view() {
                    view.recorders = names;
                }
            }
            UiEvent::Notice(text) => {
                if let Some(view) = self.room_view() {
                    view.notice = Some(text);
                }
            }
            UiEvent::EnhancedNoiseSuppression(on) => {
                // Тракт сам выключил улучшенное шумоподавление (ошибка) — окно синхронизируется.
                self.settings.enhanced_noise_suppression_on = on;
                self.save_settings();
                if let Some(view) = self.room_view() {
                    view.enhanced_noise_suppression = on;
                }
            }
            UiEvent::CaptureSources(sources) => {
                // Список нужен, только пока пользователь его ждёт: после «Отмена» окно не открывается.
                if let Some(view) = self.room_view()
                    && view.picker == SourcePicker::Loading
                {
                    view.picker = match sources {
                        Ok(sources) => SourcePicker::Listed(sources),
                        Err(error) => SourcePicker::Failed(error),
                    };
                }
            }
            UiEvent::Sharing(sharing) => {
                if let Some(view) = self.room_view() {
                    view.sharing = sharing;
                }
            }
            UiEvent::Watching(identity) => {
                if let Some(view) = self.room_view() {
                    // Другой экран: кадр прежнего не должен остаться на его месте.
                    if view.watching != identity {
                        view.watching = identity;
                        view.screen.clear();
                    }
                }
            }
            UiEvent::JoinFailed(error) => self.join_failed(error),
            UiEvent::Left { notice } => self.meeting_left(notice),
        }
    }

    /// Сессия подключилась: комната сменяет лобби; выбранные в приложении устройства
    /// применяются сразу, не дожидаясь списков (решение 10).
    fn room_connected(&mut self, room: String) {
        let joining = matches!(&self.screen, Screen::Server(state) if matches!(state.view, ServerView::Lobby(_)));
        if !joining {
            return;
        }
        let view = RoomView::new(
            room,
            self.settings.noise_suppression_on,
            self.settings.enhanced_noise_suppression_on,
        );
        if let Screen::Server(state) = &mut self.screen {
            state.view = ServerView::Room(view);
        }
        if let Some(microphone) = self.choice.microphone.clone() {
            self.send_command(SessionCommand::SelectMicrophone(microphone));
        }
        if let Some(output) = self.choice.output.clone() {
            self.send_command(SessionCommand::SelectOutput(output));
        }
    }

    /// Войти не удалось (8.6): неверная ссылка уводит с сервера — она больше не ведёт
    /// никуда; прочий отказ остаётся в лобби под кнопкой, а брошенное на входе аудио
    /// лобби строится заново: микрофон в настройках не менялся.
    fn join_failed(&mut self, error: JoinError) {
        if matches!(error, JoinError::InvalidLink) {
            let link = match &self.screen {
                Screen::Server(state) => state.link.clone(),
                _ => return,
            };
            return self.fail_server(link, ApiError::InvalidLink);
        }
        let on_lobby = matches!(&self.screen, Screen::Server(state) if matches!(state.view, ServerView::Lobby(_)));
        if !on_lobby {
            return;
        }
        // Аудио лобби при входе было брошено: без пересборки — «Микрофон выключен».
        let audio_gone = matches!(
            &self.screen,
            Screen::Server(state) if matches!(&state.view, ServerView::Lobby(lobby) if lobby.audio.is_none())
        );
        let audio = audio_gone.then(|| self.lobby_audio());
        let Screen::Server(state) = &mut self.screen else { return };
        let ServerView::Lobby(lobby) = &mut state.view else { return };
        lobby.joining = false;
        lobby.join_error = Some(error);
        if let Some(audio) = audio {
            lobby.audio = Some(audio);
        }
    }

    /// Встреча закончилась: после подтверждённого выхода окно закрывается; из комнаты
    /// без подтверждения — обрыв связи, открывается лобби того же сервера (автоматический
    /// вход заново придёт с шагом 5), причина — тостом. «Left» в лобби — поздний конец
    /// встречи после «Покинуть встречу»: там уже всё сказано.
    fn meeting_left(&mut self, notice: String) {
        self.confirm_exit = false;
        let exit_confirmed = self.exit_by.take().is_some();
        self.commands = None;
        if exit_confirmed {
            // Запись закрыта, встречу отпустило: окно закрывается.
            self.closing = true;
            return;
        }
        let in_room = matches!(&self.screen, Screen::Server(state) if matches!(state.view, ServerView::Room(_)));
        if !in_room {
            return;
        }
        self.rebuild_lobby();
        if !notice.is_empty() {
            self.toasts.push(notice);
        }
    }

    /// Лобби того же сервера заново: аудио с тем же выбором устройств и имя из настроек.
    fn rebuild_lobby(&mut self) {
        let (server_name, room) = match &self.screen {
            Screen::Server(state) => (state.info.server.name.clone(), state.info.rooms.first().cloned()),
            _ => return,
        };
        let Some(room) = room else { return };
        let user_name = self.settings.name.clone();
        let audio = self.lobby_audio();
        let lobby = Lobby::new(server_name, room, audio, user_name);
        if let Screen::Server(state) = &mut self.screen {
            state.view = ServerView::Lobby(lobby);
        }
    }

    /// Ответ проверки при запуске и «Повторить» — только тот, что ждёт текущий экран:
    /// пока запрос шёл, пользователь мог уйти на «Добавить сервер» или в лобби.
    fn apply_lookup(&mut self, outcome: LookupOutcome) {
        let waiting = matches!(&self.screen, Screen::Servers(servers) if servers.status == Status::Checking)
            && self.pending_link.as_ref() == Some(&outcome.link);
        if !waiting {
            return;
        }
        self.pending_link = None;
        match outcome.result {
            Ok(info) => self.open_server(outcome.link, info),
            Err(error) => {
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.status = Status::Failed { link: outcome.link, error };
                }
            }
        }
    }

    /// Ссылка перестала вести на сервер (запуск, опрос, вход): «Ваши серверы» со строкой
    /// состояния. Сервер в списке остаётся: помнить его или забыть — за пользователем.
    fn fail_server(&mut self, link: Link, error: ApiError) {
        self.commands = None;
        self.confirm_exit = false;
        self.pending_link = None;
        self.screen = Screen::Servers(Servers { status: Status::Failed { link, error }, forget: None });
    }

    /// Сервис признал ссылку: сервер запоминается, окно открывает лобби (8.4).
    fn open_server(&mut self, link: Link, info: ServerInfo) {
        let Some(room) = info.rooms.first().cloned() else {
            // Сервер без комнат — ответ, который не разобрать (8.4).
            return self.fail_server(link, ApiError::BadResponse);
        };
        // Сервер ставится первым в список — новый добавляет. Адрес сервиса берётся
        // из первой ссылки, по которой вошли, если его ещё не задали.
        if self.settings.server_url.is_empty() {
            self.settings.server_url = link.base.clone();
        }
        self.settings.touch_server(&info.server.id, &info.server.name, &link.url());
        self.save_settings();
        let user_name = self.settings.name.clone();
        let audio = self.lobby_audio();
        let lobby = Lobby::new(info.server.name.clone(), room, audio, user_name);
        self.screen = Screen::Server(ServerState { link, info, view: ServerView::Lobby(lobby) });
    }

    /// Опрос лобби (8.5): первый — сразу при открытии, дальше раз в 5 секунд, пока
    /// лобби открыто. Запрос уходит на канал, ответ разбирает `apply_participants`.
    fn poll_lobby(&mut self) {
        let now = Instant::now();
        let due = match &mut self.screen {
            Screen::Server(state) => match &mut state.view {
                ServerView::Lobby(lobby) => lobby.poll.due(now),
                ServerView::Room(_) => false,
            },
            _ => false,
        };
        if !due {
            return;
        }
        let (link, room_id) = match &self.screen {
            Screen::Server(state) => match &state.view {
                ServerView::Lobby(lobby) => (state.link.clone(), lobby.room.id.clone()),
                ServerView::Room(_) => return,
            },
            _ => return,
        };
        let tx = self.participants_tx.clone();
        self.rt.spawn(async move {
            let fetch_room = room_id.clone();
            let result = tokio::task::spawn_blocking(move || crate::api::fetch_participants(&link, &fetch_room))
                .await
                .unwrap_or(Err(ApiError::ServerUnavailable));
            let _ = tx.send(ParticipantsOutcome { room_id, result });
        });
    }

    /// Ответ опроса: тот же лобби читает список; неверная ссылка уводит с сервера,
    /// прочий отказ не мешает опросу продолжаться (8.5).
    fn apply_participants(&mut self, outcome: ParticipantsOutcome) {
        let same_lobby = matches!(
            &self.screen,
            Screen::Server(state)
                if matches!(&state.view, ServerView::Lobby(lobby) if lobby.room.id == outcome.room_id)
        );
        if !same_lobby {
            return; // пока ответ шёл, лобби закрылось или сменилось
        }
        match outcome.result {
            Ok(rows) => {
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else { return };
                    lobby.participants = rows;
                }
            }
            Err(ApiError::InvalidLink) => {
                let link = match &self.screen {
                    Screen::Server(state) => state.link.clone(),
                    _ => return,
                };
                self.fail_server(link, ApiError::InvalidLink);
            }
            Err(_) => {} // сервис замолчал или ответил нечитаемо: список и ритм не трогаем
        }
    }

    /// Ответ создания сервера (8.3): успех запоминает секрет, имя и сервер и открывает
    /// лобби; отказ виден в открытом диалоге — закрывшийся ответа не ждёт.
    fn apply_created(&mut self, result: Result<Created, ApiError>) {
        let success = match (&mut self.screen, result) {
            (Screen::Connect(connect), Ok(created)) => match connect.create.as_mut() {
                Some(create) => match Link::parse(&created.url) {
                    Ok(link) => {
                        // Сервис не возвращает секрет и имя пользователя: секрет — из формы
                        // диалога, имя — с экрана (решение 12).
                        let success = Some((
                            create.secret.clone(),
                            connect.name.trim().to_string(),
                            link,
                            ServerInfo { server: created.server, rooms: created.rooms },
                        ));
                        connect.create = None;
                        success
                    }
                    Err(_) => {
                        create.busy = false;
                        create.failed = Some(ApiError::BadResponse);
                        None
                    }
                },
                None => None, // диалог закрыли, пока запрос шёл
            },
            (Screen::Connect(connect), Err(error)) => {
                if let Some(create) = connect.create.as_mut() {
                    create.busy = false;
                    // 401 экран рисует под полем секрета, прочий отказ — над кнопками с «Повторить».
                    create.failed = Some(error);
                }
                None
            }
            _ => None,
        };
        let Some((secret, name, link, info)) = success else { return };
        self.settings.organizer_secret = secret;
        // «Создать» сохраняет имя, как «Войти» (решение 12), — но у диалога нет поля
        // для отказа: пустое имя после trim просто остаётся прежним.
        if !name.is_empty() {
            self.settings.name = name;
        }
        self.open_server(link, info);
    }

    /// Вход в комнату из лобби (8.6): лобби бросает аудио и опрос, сессия берёт токен
    /// и подключается; комната откроется с `UiEvent::Connected`.
    fn join_room(&mut self) {
        let Screen::Server(state) = &mut self.screen else { return };
        let ServerView::Lobby(lobby) = &mut state.view else { return };
        // Вход уже идёт (токен берётся до 10 секунд): клик по строке комнаты и второй
        // «Присоединиться» не спавнят вторую сессию.
        if lobby.joining {
            return;
        }
        lobby.joining = true;
        lobby.join_error = None;
        lobby.poll.stop();
        // Тракт микрофона и платформенное аудио лобби больше не нужны: сессия откроет свои.
        drop(lobby.audio.take());
        let target = Target {
            link: state.link.clone(),
            server_name: state.info.server.name.clone(),
            room_id: lobby.room.id.clone(),
            room_name: lobby.room.name.clone(),
        };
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

    /// «Покинуть встречу» (8.8): команда уходит сессии, лобби открывается не дожидаясь
    /// сети. Поздний конец встречи лобби не тревожит — см. `meeting_left`.
    fn leave_room(&mut self) {
        self.send_command(SessionCommand::Leave);
        self.rebuild_lobby();
    }

    /// «Выйти с сервера»: лобби бросается вместе с опросом — останавливать его отдельно
    /// (`poll.stop()`) незачем, бросается весь вид; окно возвращается к «Ваших серверах»
    /// без строки состояния, сервер остаётся в списке.
    fn exit_server(&mut self) {
        self.commands = None;
        self.pending_link = None;
        self.screen = Screen::Servers(Servers::default());
    }

    fn handle_servers_action(&mut self, action: ServersAction) {
        match action {
            ServersAction::Enter(remembered) => match Link::parse(&remembered.url) {
                Ok(link) => self.check_link(link),
                Err(_) => self.dead_link(&remembered.url),
            },
            ServersAction::OpenConnect => {
                self.pending_link = None;
                // Повторное «Добавить сервер» открывается с уже введённым (зонтик, шаг 2);
                // впервые — свежий экран с именем из настроек.
                let connect = self.connect.take().unwrap_or_else(|| Connect {
                    link_text: String::new(),
                    check: LinkCheck::default(),
                    name: self.settings.name.clone(),
                    name_error: None,
                    create: None,
                });
                self.screen = Screen::Connect(connect);
            }
            // Вопрос о забывании экран ставит сам (`state.forget`): вариант остаётся
            // зарезервированным, машина состояний снимает вопрос по `Forget`/`CancelForget`.
            ServersAction::ForgetAsk(_) => {}
            ServersAction::Forget(id) => {
                // Забытый сервер, чья проверка ещё идёт (запуск или «Повторить»), ответа
                // не ждёт: ссылка снимается с проверки, и поздний ответ отбрасывается
                // сам — иначе он открыл бы лобби и вернул сервер в список.
                let forgotten_link = self
                    .settings
                    .servers
                    .iter()
                    .find(|server| server.id == id)
                    .and_then(|server| Link::parse(&server.url).ok());
                if self.pending_link.is_some() && self.pending_link.as_ref() == forgotten_link.as_ref() {
                    self.pending_link = None;
                    if let Screen::Servers(servers) = &mut self.screen {
                        servers.status = Status::None;
                    }
                }
                self.settings.forget_server(&id);
                self.save_settings();
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.forget = None;
                }
            }
            ServersAction::CancelForget => {
                if let Screen::Servers(servers) = &mut self.screen {
                    servers.forget = None;
                }
            }
            ServersAction::Retry => {
                let link = match &self.screen {
                    Screen::Servers(servers) => match &servers.status {
                        Status::Failed { link, .. } => Some(link.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(link) = link {
                    self.check_link(link);
                }
            }
        }
    }

    fn handle_connect_action(&mut self, action: ConnectAction) {
        match action {
            ConnectAction::Back => {
                self.pending_link = None;
                // Введённое переживает «Назад»: экран целиком уходит в хранилище, а не
                // выбрасывается (зонтик, шаг 2, п. 4).
                let screen = std::mem::replace(&mut self.screen, Screen::Servers(Servers::default()));
                if let Screen::Connect(connect) = screen {
                    self.connect = Some(connect);
                }
            }
            ConnectAction::Join { name, link, info } => {
                // Имя запоминается: при следующем запуске оно уже стоит в поле (8.4).
                self.settings.name = name;
                self.save_settings();
                self.open_server(link, info);
            }
            // Диалог предзаполняет сам экран при рисовании — машине состояний делать нечего.
            ConnectAction::OpenCreate => {}
            ConnectAction::Check(link) => {
                let tx = self.check_tx.clone();
                self.rt.spawn(async move {
                    let checked = link.clone();
                    let result = tokio::task::spawn_blocking(move || crate::api::fetch_server(&checked))
                        .await
                        .unwrap_or(Err(ApiError::BadResponse));
                    let _ = tx.send((link, result));
                });
            }
            ConnectAction::Create { name, base, secret } => {
                // Форму проверил экран: запрос уходит, «Создать» ждёт ответа недоступной.
                if let Screen::Connect(connect) = &mut self.screen
                    && let Some(create) = connect.create.as_mut()
                {
                    create.busy = true;
                }
                let tx = self.created_tx.clone();
                self.rt.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || crate::api::create_server(&base, &secret, &name))
                        .await
                        .unwrap_or(Err(ApiError::BadResponse));
                    let _ = tx.send(result);
                });
            }
            // Диалог экран уже закрыл: поздний ответ отбрасывается в `apply_created`.
            ConnectAction::CancelCreate => {}
        }
    }

    fn handle_lobby_action(&mut self, action: LobbyAction) {
        match action {
            LobbyAction::Join | LobbyAction::RoomRow => self.join_room(),
            LobbyAction::ExitServer => self.exit_server(),
            LobbyAction::CopyLink => {
                let Screen::Server(state) = &mut self.screen else { return };
                let ServerView::Lobby(lobby) = &mut state.view else { return };
                // Пункт меню закрывает его: иначе меню остаётся раскрытым поверх лобби.
                lobby.menu_open = false;
                let url = state.link.url();
                self.ctx.copy_text(url);
                self.toasts.push("Ссылка скопирована".to_string());
            }
            LobbyAction::SelectMicrophone(id) => {
                let Screen::Server(state) = &mut self.screen else { return };
                let ServerView::Lobby(lobby) = &mut state.view else { return };
                let Some(audio) = lobby.audio.as_mut() else { return };
                audio.select_microphone(id);
                self.choice = audio.choice.clone();
            }
            LobbyAction::SelectOutput(id) => {
                let Screen::Server(state) = &mut self.screen else { return };
                let ServerView::Lobby(lobby) = &mut state.view else { return };
                let Some(audio) = lobby.audio.as_mut() else { return };
                audio.select_output(id);
                self.choice = audio.choice.clone();
            }
            LobbyAction::SaveName(name) => {
                let name = name.trim().to_string();
                // Пустое имя экран не пропускает (решение 19): до сюда не доходит.
                if name.is_empty() {
                    return;
                }
                self.settings.name = name.clone();
                self.save_settings();
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else { return };
                    lobby.name_draft = None;
                    // Строка пользователя показывает сохранённое имя; комната увидит его
                    // при следующем входе — об этом и тост.
                    lobby.user_name = name;
                }
                self.toasts.push("Имя изменено. Новое имя появится при следующем входе в комнату".to_string());
            }
            LobbyAction::CancelName => {
                if let Screen::Server(state) = &mut self.screen {
                    let ServerView::Lobby(lobby) = &mut state.view else { return };
                    lobby.name_draft = None;
                }
            }
        }
    }

    fn handle_room_action(&mut self, action: RoomAction) {
        let command = match action {
            RoomAction::CopyLink => {
                let Screen::Server(state) = &self.screen else { return };
                let url = state.link.url();
                self.ctx.copy_text(url);
                self.toasts.push("Ссылка скопирована".to_string());
                return;
            }
            RoomAction::StopRecording => SessionCommand::StopRecording,
            RoomAction::PickScreenSource => {
                if let Some(view) = self.room_view() {
                    view.picker = SourcePicker::Loading;
                }
                self.send_command(SessionCommand::ListCaptureSources);
                return;
            }
            RoomAction::StartScreenShare(target) => {
                if let Some(view) = self.room_view() {
                    view.picker = SourcePicker::Closed;
                    view.sharing = Sharing::Starting;
                }
                self.send_command(SessionCommand::StartScreenShare { target });
                return;
            }
            RoomAction::StopScreenShare => SessionCommand::StopScreenShare,
            RoomAction::Watch(identity) => SessionCommand::Watch(identity),
            RoomAction::ToggleMicrophone => {
                let on = match self.room_view() {
                    Some(view) => !view.participants.iter().any(|row| row.is_self && row.microphone_on),
                    None => return,
                };
                // Состояние запоминается: следующий вход сразу публикует микрофон в нём.
                self.settings.microphone_on = on;
                self.save_settings();
                SessionCommand::SetMicrophone(on)
            }
            RoomAction::ToggleNoiseSuppression => {
                // Состояние запоминается: следующий вход стартует тракт с тем же фильтром.
                let on = !self.settings.noise_suppression_on;
                self.settings.noise_suppression_on = on;
                self.save_settings();
                if let Some(view) = self.room_view() {
                    view.noise_suppression = on;
                }
                SessionCommand::SetNoiseSuppression(on)
            }
            RoomAction::ToggleEnhancedNoiseSuppression => {
                // Состояние запоминается: следующий вход стартует тракт с тем же тумблером.
                let on = !self.settings.enhanced_noise_suppression_on;
                self.settings.enhanced_noise_suppression_on = on;
                self.save_settings();
                if let Some(view) = self.room_view() {
                    view.enhanced_noise_suppression = on;
                }
                SessionCommand::SetEnhancedNoiseSuppression(on)
            }
            RoomAction::SelectMicrophone(id) => {
                // Выбор запоминается на время жизни приложения (решение 10): лобби и
                // следующий вход начнутся с него.
                self.choice.microphone = Some(id.clone());
                SessionCommand::SelectMicrophone(id)
            }
            RoomAction::SelectOutput(id) => {
                self.choice.output = Some(id.clone());
                SessionCommand::SelectOutput(id)
            }
            RoomAction::Leave => {
                self.leave_room();
                return;
            }
            RoomAction::HideNotice => {
                if let Some(view) = self.room_view() {
                    view.notice = None;
                }
                return;
            }
            // Диалог системный и модальный: окно ждёт выбора, встреча в это время идёт,
            // поэтому действие обрабатывает `ui`, где есть кадр окна.
            RoomAction::StartRecording => return,
        };
        self.send_command(command);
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
        if let Screen::Server(state) = &mut self.screen {
            let ServerView::Room(view) = &mut state.view else { return };
            view.screen.refresh(ctx, &self.frames, &self.screen_target);
        }
    }

    /// Желаемый вид окна по экрану (P5): вход — 760×600 и меньше не бывает, сервер —
    /// 1280×800 с минимумом 960×600.
    fn desired_window(&self) -> DesiredWindow {
        match &self.screen {
            Screen::Server(state) => DesiredWindow {
                title: format!("{} — {}", state.info.server.name, APP_NAME),
                size: (1280.0, 800.0),
                min: (960.0, 600.0),
            },
            _ => DesiredWindow { title: APP_NAME.to_string(), size: (760.0, 600.0), min: (760.0, 600.0) },
        }
    }

    /// Вид окна меняется только при смене экрана: команды каждый кадр не шлются.
    fn apply_window(&mut self, ctx: &egui::Context) {
        let desired = self.desired_window();
        if self.window.as_ref() == Some(&desired) {
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(desired.title.clone()));
        let (width, height) = desired.size;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(width, height)));
        let (min_width, min_height) = desired.min;
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(egui::vec2(min_width, min_height)));
        self.window = Some(desired);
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
        self.poll_lobby();
        self.refresh_screen(ctx);
        self.apply_window(ctx);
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
        // Один клон контекста на кадр: экранам он нужен рядом с `&mut ui`.
        let ctx = ui.ctx().clone();
        let mut servers_actions = Vec::new();
        let mut connect_actions = Vec::new();
        let mut lobby_actions = Vec::new();
        let mut room_actions = Vec::new();
        match &mut self.screen {
            Screen::Servers(state) => servers_actions = crate::servers_screen::show(ui, state, &self.settings),
            Screen::Connect(state) => connect_actions = crate::connect_screen::show(ui, &ctx, state, &self.settings),
            Screen::Server(state) => match &mut state.view {
                ServerView::Lobby(lobby) => lobby_actions = crate::lobby_screen::show(ui, &ctx, lobby),
                ServerView::Room(view) => {
                    room_actions = crate::room_screen::show(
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
            },
        }
        for action in servers_actions {
            self.handle_servers_action(action);
        }
        for action in connect_actions {
            self.handle_connect_action(action);
        }
        for action in lobby_actions {
            self.handle_lobby_action(action);
        }
        for action in room_actions {
            if let RoomAction::StartRecording = action {
                if let Some(parent) = pick_recording_folder(frame) {
                    self.send_command(SessionCommand::StartRecording { parent });
                }
            } else {
                self.handle_room_action(action);
            }
        }
        // Вопрос о выходе во время записи — поверх экрана.
        if self.confirm_exit {
            for action in crate::room_screen::show_exit_confirmation(&ctx) {
                self.apply_exit(action);
            }
        }
        // Тосты — последними: поверх всего нарисованного.
        self.toasts.show(ui, &ctx);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };

    use super::*;
    use crate::api::{ApiParticipant, RoomInfo, ServerBrief};
    use crate::connect_screen::{Connect, CreateServer};
    use crate::devices::DeviceChoice;
    use crate::link_check::LinkCheck;
    use crate::lobby_screen::{Lobby, LobbyAction};
    use crate::room_screen::RoomAction;
    use crate::screen_capture::{CaptureKind, CaptureTarget};
    use crate::servers_screen::{Servers, ServersAction, Status};
    use crate::session::JoinError;
    use kiotalk_core::settings::RememberedServer;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    const URL: &str = "https://<service-domain>/j#s=Ab3xYzQwEr12Cd5LmNo9Pq";
    const SERVICE: &str = "https://<service-domain>";

    /// Свой файл настроек на тест: окно сохраняет в него список серверов.
    fn settings_path() -> PathBuf {
        let unique = format!("kiotalk-app-{}-{}.toml", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        std::env::temp_dir().join(unique)
    }

    fn link() -> Link {
        Link::parse(URL).unwrap()
    }

    fn room() -> RoomInfo {
        RoomInfo { id: "default".into(), name: "Default".into() }
    }

    fn server() -> ServerInfo {
        ServerInfo { server: ServerBrief { id: "Ab3xYzQwEr12".into(), name: "Штаб".into() }, rooms: vec![room()] }
    }

    /// Приложение без чтения настроек пользователя. Runtime `current_thread`: задачи
    /// проверок (запуск, «Повторить», опрос) стоят в очереди, пока тест не прогонит
    /// runtime, — сеть в тестах не трогается. `LobbyAudio::start` требует tokio-контекст:
    /// лобби строится под `rt.enter()`.
    fn app() -> App {
        let (tx, rx) = mpsc::unbounded_channel();
        let (lookup_tx, lookup_rx) = mpsc::unbounded_channel();
        let (check_tx, check_rx) = mpsc::unbounded_channel();
        let (participants_tx, participants_rx) = mpsc::unbounded_channel();
        let (created_tx, created_rx) = mpsc::unbounded_channel();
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
            check_tx,
            check_rx,
            participants_tx,
            participants_rx,
            created_tx,
            created_rx,
            commands: None,
            settings: Settings::default(),
            settings_path: settings_path(),
            screen: Screen::Servers(Servers::default()),
            connect: None,
            pending_link: None,
            choice: DeviceChoice::default(),
            toasts: Toasts::default(),
            window: None,
            confirm_exit: false,
            exit_by: None,
            closing: false,
        }
    }

    /// Приложение на запуске с одним запомненным сервером: проверка его ссылки началась.
    /// Имя в списке — прежнее: проверка обновит его по ответу сервиса.
    fn app_at_launch() -> App {
        let mut app = app();
        app.settings.servers = vec![RememberedServer { id: "Ab3xYzQwEr12".into(), name: "Старое имя".into(), url: URL.into() }];
        app.launch();
        app
    }

    /// Приложение в лобби «Штаба». Тракт микрофона не стартуется (`microphone_on: false`):
    /// тесты не занимают настоящий микрофон, платформенного аудио достаточно.
    fn app_in_lobby() -> App {
        let mut app = app();
        let audio = { let _guard = app.rt.enter(); LobbyAudio::start(false, false, false) };
        app.screen = Screen::Server(ServerState {
            link: link(),
            info: server(),
            view: ServerView::Lobby(Lobby::new("Штаб".into(), room(), audio, "Дима".into())),
        });
        app
    }

    /// Приложение в комнате: вход из лобби доведён до события `Connected`.
    fn app_in_room() -> App {
        let mut app = app_in_lobby();
        app.join_room();
        let _ = app.tx.send(UiEvent::Connected { room: "Default".to_string() });
        app.pump_events();
        app
    }

    /// Приложение на экране «Добавить сервер» с открытым диалогом «Создать сервер».
    fn app_in_connect() -> App {
        let mut app = app();
        app.screen = Screen::Connect(Connect {
            link_text: String::new(),
            check: LinkCheck::default(),
            name: "Дима".into(),
            name_error: None,
            create: Some(CreateServer {
                name: "Штаб".into(),
                secret: "organizer".into(),
                url: format!("{SERVICE}/sub"),
                ..Default::default()
            }),
        });
        app
    }

    /// Ответ проверки при запуске по ссылке, которая ушла последней.
    fn lookup(app: &App, result: Result<ServerInfo, ApiError>) -> LookupOutcome {
        LookupOutcome { link: app.pending_link().unwrap(), result }
    }

    #[test]
    fn launch_with_servers_checks_the_first_one_and_opens_the_lobby() {
        let mut app = app_at_launch();
        assert!(matches!(app.screen, Screen::Servers(_)), "запуск с серверами — «Ваши серверы» с проверкой");
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert_eq!(servers.status, Status::Checking, "первый сервер проверяется сразу");
        let _ = app.lookup_tx.send(lookup(&app, Ok(server())));
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        assert_eq!(state.info.server.name, "Штаб", "имя в списке обновилось по ответу сервиса");
        assert!(matches!(state.view, ServerView::Lobby(_)));
        assert!(app.settings.servers.first().map(|s| s.id.as_str()) == Some("Ab3xYzQwEr12"), "сервер запомнен");
    }

    #[test]
    fn launch_with_a_dead_link_shows_the_status_line() {
        let mut app = app_at_launch();
        let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::InvalidLink)));
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert!(matches!(servers.status, Status::Failed { error: ApiError::InvalidLink, .. }));
    }

    #[test]
    fn remembered_server_with_an_unreadable_url_shows_the_status_line() {
        // Ссылку в списке пишет сам клиент — она всегда читается; испорченный вручную
        // файл настроек показывает тот же отказ, что и сервис: проверять нечего.
        let mut app = app();
        app.settings.servers = vec![RememberedServer { id: "x".into(), name: "Штаб".into(), url: "не ссылка".into() }];
        app.launch();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert!(matches!(servers.status, Status::Failed { error: ApiError::InvalidLink, .. }));
        assert!(app.pending_link.is_none(), "нечитаемую ссылку в проверку не берут");
    }

    #[test]
    fn checked_link_remembers_the_server_and_hands_the_room_to_the_session() {
        let path = settings_path();
        let mut app = app_at_launch();
        app.settings_path = path.clone();
        let _ = app.lookup_tx.send(lookup(&app, Ok(server())));
        app.pump_events();
        let remembered = RememberedServer { id: "Ab3xYzQwEr12".into(), name: "Штаб".into(), url: URL.into() };
        assert_eq!(app.settings.servers, vec![remembered.clone()], "сервер остаётся первым в списке");
        assert_eq!(app.settings.server_url, SERVICE, "адрес сервиса — из первой ссылки");
        // Список серверов переживёт перезапуск: он в файле настроек.
        assert_eq!(Settings::load(&path).unwrap().servers, vec![remembered.clone()]);
        // Повторный вход по той же ссылке не дублирует сервер.
        app.exit_server();
        app.handle_servers_action(ServersAction::Enter(remembered.clone()));
        let _ = app.lookup_tx.send(lookup(&app, Ok(server())));
        app.pump_events();
        assert_eq!(app.settings.servers, vec![remembered.clone()]);
        // Вход в комнату запускает сессию.
        app.join_room();
        assert!(app.commands.is_some(), "сессия комнаты запущена");
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert!(lobby.joining, "лобби показывает, что вход идёт");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn failed_link_check_returns_to_the_servers_screen_with_the_spec_text() {
        let mut app = app_at_launch();
        let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::InvalidLink)));
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        let Status::Failed { link, error } = &servers.status else { panic!("ожидается строка состояния") };
        assert_eq!(*error, ApiError::InvalidLink);
        assert_eq!(error.text(), "Ссылка неверна. Попросите её у участников сервера.");
        assert_eq!(link.url(), URL, "«Повторить» знает, какую ссылку проверять");

        // Недоступный сервер отвечает с «Повторить»: она запускает проверку заново.
        let mut app = app_at_launch();
        let _ = app.lookup_tx.send(lookup(&app, Err(ApiError::ServerUnavailable)));
        app.pump_events();
        app.handle_servers_action(ServersAction::Retry);
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert_eq!(servers.status, Status::Checking, "«Повторить» запускает проверку заново");
        assert_eq!(app.pending_link().unwrap().url(), URL);
    }

    #[test]
    fn server_without_rooms_is_an_unreadable_answer() {
        let mut app = app_at_launch();
        let mut empty = server();
        empty.rooms.clear();
        let _ = app.lookup_tx.send(lookup(&app, Ok(empty)));
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        let Status::Failed { error, .. } = &servers.status else { panic!("ожидается строка состояния") };
        assert_eq!(*error, ApiError::BadResponse);
        assert_eq!(error.text(), "Сервер вернул нечитаемый ответ");
        assert!(!error.retryable(), "у нечитаемого ответа «Повторить» нет");
        assert!(app.commands.is_none(), "сессии без комнаты нет");
        assert_eq!(
            app.settings.servers.first().map(|s| s.name.as_str()),
            Some("Старое имя"),
            "сервер без комнат не запоминается: список не тронут"
        );
    }

    #[test]
    fn lobby_poll_stops_when_leaving_the_server() {
        let mut app = app_in_lobby();
        let now = Instant::now();
        let Screen::Server(state) = &mut app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &mut state.view else { panic!("ожидается лобби") };
        assert!(lobby.poll.due(now), "первый опрос сразу");
        // (запрос уходит из `logic`; здесь — сам факт остановки при выходе)
        app.exit_server();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert_eq!(servers.status, Status::None);
        // Сессия не запущена: опрос был единственной активностью.
        assert!(app.commands.is_none());
    }

    #[test]
    fn lobby_poll_answer_updates_the_participants_or_leaves_the_server() {
        let mut app = app_in_lobby();
        let rows = vec![ApiParticipant { identity: "a".into(), name: "Анна".into(), microphone_on: true, screen_on: false }];
        let _ = app.participants_tx.send(ParticipantsOutcome { room_id: "default".into(), result: Ok(rows) });
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert_eq!(lobby.participants.len(), 1, "список комнаты обновлён");
        // Ответ про другую комнату (лобби уже другое) не применяется.
        let _ = app.participants_tx.send(ParticipantsOutcome { room_id: "другая".into(), result: Ok(Vec::new()) });
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert_eq!(lobby.participants.len(), 1);
        // Ссылку сервис больше не знает: лобби уводит на «Ваши серверы» со строкой.
        let _ = app.participants_tx.send(ParticipantsOutcome { room_id: "default".into(), result: Err(ApiError::InvalidLink) });
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert!(matches!(servers.status, Status::Failed { error: ApiError::InvalidLink, .. }));
    }

    #[test]
    fn join_failure_routes_by_kind() {
        let mut app = app_in_lobby();
        app.join_room(); // starting session: commands is Some
        let _ = app.tx.send(UiEvent::JoinFailed(JoinError::Unavailable));
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("остаёмся на сервере") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert_eq!(lobby.join_error, Some(JoinError::Unavailable));
        assert!(!lobby.joining);

        let mut app = app_in_lobby();
        app.join_room();
        let _ = app.tx.send(UiEvent::JoinFailed(JoinError::InvalidLink));
        app.pump_events();
        let Screen::Servers(servers) = &app.screen else { panic!("403 ведёт на «Ваши серверы»") };
        assert!(matches!(servers.status, Status::Failed { error: ApiError::InvalidLink, .. }));
        assert!(app.commands.is_none(), "сессия закрыта");
    }

    /// После неудачного входа лобби снова с аудио: брошенный на входе тракт построен
    /// заново, потому что в настройках микрофон не выключали.
    #[test]
    fn failed_join_rebuilds_the_lobby_audio() {
        let mut app = app_in_lobby();
        app.settings.microphone_on = true;
        app.join_room();
        let _ = app.tx.send(UiEvent::JoinFailed(JoinError::Unavailable));
        app.pump_events();
        let Screen::Server(state) = &app.screen else { panic!("остаёмся на сервере") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert!(lobby.audio.is_some(), "аудио лобби построено заново");
        // В отрисовке нет «Микрофон выключен»: тракт снова живой, селект микрофона на месте.
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            ..Default::default()
        };
        let Screen::Server(state) = &mut app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &mut state.view else { panic!("ожидается лобби") };
        ctx.run_ui(input.clone(), |ui| {
            let _ = crate::lobby_screen::show(ui, &ctx, lobby);
        })
        .drop_without_applying_deltas();
        let mut output = ctx.run_ui(input, |ui| {
            let _ = crate::lobby_screen::show(ui, &ctx, lobby);
        });
        let shapes: Vec<_> = output.shapes.drain(..).collect();
        output.drop_without_applying_deltas();
        assert!(
            !shapes.iter().any(|clipped| matches!(&clipped.shape, egui::Shape::Text(t) if t.galley.text() == "Микрофон выключен")),
            "«Микрофон выключен» не показан"
        );
        assert!(
            shapes.iter().any(|clipped| matches!(&clipped.shape, egui::Shape::Text(t) if t.galley.text() == "Микрофон")),
            "селект микрофона на месте"
        );
    }

    #[test]
    fn second_join_does_not_start_a_second_session() {
        let mut app = app_in_lobby();
        app.join_room();
        let frames = Arc::clone(&app.frames);
        // Вход уже идёт: клик по строке комнаты и второй «Присоединиться» сессию не
        // перезапускают — очередь кадров осталась та же.
        app.join_room();
        assert!(Arc::ptr_eq(&frames, &app.frames), "вторая сессия не спавнилась");
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert!(lobby.joining, "вход по-прежнему идёт");
    }

    #[test]
    fn leaving_the_room_returns_to_the_lobby_without_waiting_for_the_network() {
        let mut app = app_in_room();
        app.handle_room_action(RoomAction::Leave);
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })), "лобби открылось сразу");
        assert!(app.commands.is_some(), "сессии ушла команда Leave");
        // Поздний Left лобби не тревожит.
        let _ = app.tx.send(UiEvent::Left { notice: String::new() });
        app.pump_events();
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })));
        assert!(app.commands.is_none(), "встреча закончилась");
    }

    #[test]
    fn copy_link_shows_the_toast() {
        let mut app = app_in_lobby();
        {
            let Screen::Server(state) = &mut app.screen else { panic!("ожидается сервер") };
            let ServerView::Lobby(lobby) = &mut state.view else { panic!("ожидается лобби") };
            lobby.menu_open = true;
        }
        app.handle_lobby_action(LobbyAction::CopyLink);
        assert!(app.toasts.texts(Instant::now()).iter().any(|t| *t == "Ссылка скопирована"));
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert!(!lobby.menu_open, "меню сервера закрылось по клику пункта");
        // Буфер обмена проверяется живой приёмкой: без окна вставки нет.
    }

    #[test]
    fn saved_name_lands_in_the_settings_and_shows_the_toast() {
        let mut app = app_in_lobby();
        app.handle_lobby_action(LobbyAction::SaveName("Дима".into()));
        assert_eq!(app.settings.name, "Дима");
        let Screen::Server(state) = &app.screen else { panic!("ожидается сервер") };
        let ServerView::Lobby(lobby) = &state.view else { panic!("ожидается лобби") };
        assert_eq!(lobby.name_draft, None, "поповер имени закрылся");
        assert_eq!(lobby.user_name, "Дима", "строка пользователя показывает сохранённое имя");
        assert!(app.toasts.texts(Instant::now()).iter().any(|t| *t == "Имя изменено. Новое имя появится при следующем входе в комнату"));
    }

    #[test]
    fn create_success_saves_the_secret_and_opens_the_lobby() {
        let mut app = app_in_connect();
        let secret = "organizer";
        let created = Created {
            server: ServerBrief { id: "Ab3xYzQwEr12".into(), name: "Штаб".into() },
            rooms: vec![room()],
            url: URL.into(),
        };
        let _ = app.created_tx.send(Ok(created));
        app.pump_events();
        assert_eq!(app.settings.organizer_secret, secret);
        assert_eq!(app.settings.name, "Дима", "«Создать» сохраняет имя с экрана (решение 12)");
        assert_eq!(app.settings.server_url, SERVICE, "адрес сервиса — из первого созданного");
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })));
        assert_eq!(app.settings.servers.first().map(|s| s.name.as_str()), Some("Штаб"));
    }

    #[test]
    fn create_does_not_save_an_empty_name() {
        let mut app = app_in_connect();
        let Screen::Connect(connect) = &mut app.screen else { panic!("ожидается «Добавить сервер»") };
        connect.name = "   ".into();
        app.settings.name = "Анна".into();
        let created = Created {
            server: ServerBrief { id: "Ab3xYzQwEr12".into(), name: "Штаб".into() },
            rooms: vec![room()],
            url: URL.into(),
        };
        let _ = app.created_tx.send(Ok(created));
        app.pump_events();
        assert_eq!(app.settings.name, "Анна", "пустое имя после trim не сохраняется");
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })), "сервер открывается");
    }

    #[test]
    fn create_failure_lands_in_the_dialog() {
        let mut app = app_in_connect();
        let _ = app.created_tx.send(Err(ApiError::BadOrganizerSecret));
        app.pump_events();
        let Screen::Connect(connect) = &app.screen else { panic!("ожидается «Добавить сервер»") };
        let create = connect.create.as_ref().expect("диалог открыт");
        assert_eq!(create.failed, Some(ApiError::BadOrganizerSecret), "401 экран рисует под полем секрета");

        let mut app = app_in_connect();
        let _ = app.created_tx.send(Err(ApiError::ServerUnavailable));
        app.pump_events();
        let Screen::Connect(connect) = &app.screen else { panic!("ожидается «Добавить сервер»") };
        let create = connect.create.as_ref().expect("диалог открыт");
        assert_eq!(create.failed, Some(ApiError::ServerUnavailable), "недоступен — над кнопками с «Повторить»");

        // Текст 401 рисует сам экран: отказ в `failed` показывается под полем секрета.
        let ctx = egui::Context::default();
        let mut connect = Connect {
            link_text: String::new(),
            check: LinkCheck::default(),
            name: String::new(),
            name_error: None,
            create: Some(CreateServer {
                name: "Штаб".into(),
                secret: "с".into(),
                url: SERVICE.into(),
                busy: false,
                failed: Some(ApiError::BadOrganizerSecret),
                ..Default::default()
            }),
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760.0, 600.0))),
            ..Default::default()
        };
        ctx.run_ui(input.clone(), |ui| {
            let _ = crate::connect_screen::show(ui, &ctx, &mut connect, &Settings::default());
        })
        .drop_without_applying_deltas();
        let mut output = ctx.run_ui(input, |ui| {
            let _ = crate::connect_screen::show(ui, &ctx, &mut connect, &Settings::default());
        });
        let shapes: Vec<_> = output.shapes.drain(..).collect();
        output.drop_without_applying_deltas();
        assert!(
            shapes.iter().any(|clipped| matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text() == "Неверный секрет организатора")),
            "«Неверный секрет организатора» не нарисован под полем секрета"
        );
    }

    /// Идёт ли запись: её нельзя оборвать закрытием окна без вопроса.
    #[test]
    fn only_active_recording_blocks_closing() {
        let with_recording = |recording| {
            let mut app = app_in_room();
            if let Some(view) = app.room_view() {
                view.recording = recording;
            }
            app
        };
        assert!(with_recording(RecordingState::Active(PathBuf::from("C:/Записи"))).recording_active());
        assert!(!with_recording(RecordingState::Finished(PathBuf::from("C:/Записи"))).recording_active());
        assert!(!with_recording(RecordingState::Idle).recording_active());
        assert!(!app_in_lobby().recording_active(), "в лобби записи нет");
        assert!(!app_in_connect().recording_active(), "на входе записи нет");
    }

    #[test]
    fn exit_question_does_not_outlive_the_meeting() {
        let mut app = app_in_room();
        app.confirm_exit = true;
        let _ = app.tx.send(UiEvent::Left { notice: String::new() });
        app.pump_events();
        assert!(!app.confirm_exit, "вопрос о выходе остался после конца встречи");
        assert!(matches!(app.screen, Screen::Server(ServerState { view: ServerView::Lobby(_), .. })));
        assert!(app.commands.is_none(), "сессии больше нет");
    }

    #[test]
    fn screen_events_update_the_room_view() {
        let mut app = app_in_room();
        let target = CaptureTarget { kind: CaptureKind::Screen, id: 1, label: "Монитор 1".to_string() };
        {
            let view = app.room_view().expect("встреча открыта");
            view.picker = SourcePicker::Loading;
        }
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Active("Монитор 1".to_string())));
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![target.clone()])));
        app.pump_events();
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.sharing, Sharing::Active("Монитор 1".to_string()));
        assert_eq!(view.watching.as_deref(), Some("a"));
        assert_eq!(view.picker, SourcePicker::Listed(vec![target]));
    }

    #[test]
    fn source_list_opens_only_a_picker_that_is_waiting() {
        let mut app = app_in_room();
        let target = CaptureTarget { kind: CaptureKind::Window, id: 7, label: "Документ".to_string() };
        // Пользователь уже передумал: список не открывает окно заново.
        let _ = app.tx.send(UiEvent::CaptureSources(Ok(vec![target])));
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Starting));
        let _ = app.tx.send(UiEvent::Sharing(Sharing::Idle));
        app.pump_events();
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.picker, SourcePicker::Closed);
        assert_eq!(view.sharing, Sharing::Idle);
    }

    #[test]
    fn new_frame_reaches_the_texture_until_the_choice_changes() {
        let mut app = app_in_room();
        {
            let view = app.room_view().expect("встреча открыта");
            view.watching = Some("a".to_string());
        }
        app.frames.replace(app.frames.generation(), (8, 8), egui::ColorImage::filled([8, 8], egui::Color32::WHITE));
        let ctx = app.ctx.clone();
        app.refresh_screen(&ctx);
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.screen.size(), Some((8, 8)), "кадр загружен в текстуру");

        // Тот же выбор повторно: кадр остаётся.
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        let _ = app.tx.send(UiEvent::Watching(Some("a".to_string())));
        app.pump_events();
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.screen.size(), Some((8, 8)));

        // Другой выбор: прежний кадр сбрасывается.
        let _ = app.tx.send(UiEvent::Watching(Some("b".to_string())));
        app.pump_events();
        let view = app.room_view().expect("встреча открыта");
        assert_eq!(view.watching.as_deref(), Some("b"));
        assert_eq!(view.screen.size(), None, "кадр прежнего экрана сброшен");
    }

    #[test]
    fn forgetting_the_server_being_checked_ignores_the_late_answer() {
        let mut app = app_at_launch();
        let remembered = app.settings.servers[0].clone();
        let pending = app.pending_link().unwrap();
        // Проверка запуска ещё идёт, а пользователь уже забыл сервер.
        app.handle_servers_action(ServersAction::Forget(remembered.id.clone()));
        assert!(app.settings.servers.is_empty(), "сервер забыт");
        assert_eq!(app.pending_link(), None, "проверка снята");
        let Screen::Servers(servers) = &app.screen else { panic!("ожидается «Ваши серверы»") };
        assert_eq!(servers.status, Status::None, "строка состояния снята");
        // Поздний ответ не открывает лобби и не возвращает сервер в список.
        let _ = app.lookup_tx.send(LookupOutcome { link: pending, result: Ok(server()) });
        app.pump_events();
        assert!(matches!(app.screen, Screen::Servers(_)), "лобби не открылось");
        assert!(app.settings.servers.is_empty(), "сервер не вернулся в список");
    }

    #[test]
    fn back_and_back_into_connect_keeps_the_typed_link() {
        let mut app = app();
        app.handle_servers_action(ServersAction::OpenConnect);
        let Screen::Connect(connect) = &mut app.screen else { panic!("ожидается «Добавить сервер»") };
        connect.link_text = URL.into();
        connect.name = "Дима".into();
        connect.check.on_edit(URL, Instant::now());
        app.handle_connect_action(ConnectAction::Back);
        app.handle_servers_action(ServersAction::OpenConnect);
        let Screen::Connect(connect) = &mut app.screen else { panic!("ожидается «Добавить сервер»") };
        assert_eq!(connect.link_text, URL, "введённая ссылка на месте");
        assert_eq!(connect.name, "Дима", "имя тоже сохранилось");
        // Проверка продолжается с того же места: созревшая ссылка уйдёт в запрос.
        let link = connect.check.due(Instant::now() + Duration::from_millis(400));
        assert_eq!(link.map(|l| l.url()), Some(URL.to_string()), "состояние проверки сохранено");
    }

    #[test]
    fn window_kind_follows_the_screen() {
        let entry = DesiredWindow { title: "kiotalk".into(), size: (760.0, 600.0), min: (760.0, 600.0) };
        let server = DesiredWindow { title: "Штаб — kiotalk".into(), size: (1280.0, 800.0), min: (960.0, 600.0) };
        assert_eq!(app().desired_window(), entry, "вход — узкое окно без уменьшения");
        assert_eq!(
            app_in_connect().desired_window(),
            entry,
            "«Добавить сервер» — тоже вход"
        );
        assert_eq!(app_in_lobby().desired_window(), server, "сервер — широкое окно с минимумом");
    }
}
